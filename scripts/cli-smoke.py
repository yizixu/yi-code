"""用临时数据目录验收模拟 ACP 版 CLI 的桌面、无窗口宿主和双向交接。"""

import argparse
import json
import os
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from importlib import import_module
from pathlib import Path
from queue import Empty, Queue
import subprocess
import tempfile
from threading import Barrier, Thread
import time
import uuid


ROOT = Path(__file__).resolve().parents[1]
RELEASE = ROOT / "target" / "release"
APP = RELEASE / "yi-code-acp-smoke.exe"
MCP_SMOKE = import_module("mcp-smoke")


def wait_for(read, label):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(0.08)
    raise AssertionError(label)


@contextmanager
def watch_session(cli, env, slug):
    process = subprocess.Popen([cli, "session", "watch", slug, "--json"], env=env,
                               stdout=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
    lines = Queue()

    def read_stdout():
        try:
            for line in process.stdout:
                lines.put(line)
        finally:
            lines.put(None)

    last = None

    def read(label, matches=None):
        nonlocal last
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            try:
                line = lines.get(timeout=max(0, deadline - time.monotonic()))
            except Empty:
                break
            assert line and line.endswith(b"\n"), (label, "订阅提前结束", process.poll(), line, last)
            body = json.loads(line.decode("utf-8"))
            assert body["ok"] is True, (label, body)
            snapshot = body["result"]
            assert snapshot["session_id"] == slug and isinstance(snapshot["name"], str), snapshot
            assert isinstance(snapshot["status"], str), snapshot
            assert isinstance(snapshot["can_steer"], bool) and isinstance(snapshot["unread"], bool), snapshot
            assert snapshot["active_turn_id"] == next(iter(snapshot["active_messages"]), None), snapshot
            for key in ("messages", "queue", "approvals", "questions", "active_messages"):
                assert isinstance(snapshot[key], list), snapshot
            assert snapshot != last, (label, "重复推送相同快照", snapshot)
            last = snapshot
            if matches is None or matches(snapshot):
                return snapshot
        raise AssertionError((label, "等待订阅超时", process.poll(), last))

    reader = Thread(target=read_stdout, daemon=True)
    reader.start()
    try:
        yield read
        assert process.poll() is None, ("订阅提前退出", process.returncode, last)
    finally:
        if process.poll() is None:
            process.terminate()
        process.wait(timeout=5)
        reader.join(timeout=2)
        assert not reader.is_alive(), "订阅读取线程未退出"
        process.stdout.close()


@contextmanager
def session_window(start_app, log, prefix, *args):
    import win32gui
    import win32process
    import winerror
    from pywinauto import Application

    app = start_app(*args)
    handle = None

    def find_window():
        assert app.poll() is None, ("订阅窗口提前退出", app.returncode)
        windows = []

        def inspect(hwnd, _):
            if (win32process.GetWindowThreadProcessId(hwnd)[1] == app.pid and win32gui.IsWindowVisible(hwnd)
                    and win32gui.GetWindowText(hwnd).startswith(prefix)):
                windows.append(hwnd)
            return True

        try:
            win32gui.EnumWindows(inspect, None)
        except win32gui.error as error:
            # 快照到达时窗口标题长度可能在两次系统读取之间变化。
            if error.winerror != winerror.ERROR_INSUFFICIENT_BUFFER:
                raise
            return None
        return next(iter(windows), None)

    try:
        handle = wait_for(find_window, f"未找到订阅窗口 {prefix}")
        window = Application(backend="uia").connect(handle=handle).window(handle=handle)

        def control(label, kind="Button"):
            item = window.child_window(title=label, control_type=kind)
            item.wait("exists enabled", timeout=8)
            return item

        yield app, window, control
    finally:
        MCP_SMOKE.stop_app(app, handle, log)


@contextmanager
def watch_window(start_app, slug, log, *, main_chat=False, latest=False):
    if start_app is None:
        yield (lambda snapshot: None), None, None
        return

    import win32gui

    args = () if latest else (slug,)
    prefix = ("主聊天 · " if main_chat else "") + f"yi-code · 会话 · {slug}"
    mode = "--connect" if main_chat else "--watch-session"
    with session_window(start_app, log, prefix, mode, *args) as (app, window, control):
        handle = window.handle

        def check_title(snapshot):
            tail = snapshot["messages"][-1]["text"][-16:] if snapshot["messages"] else ""
            title = (f"{prefix} · {snapshot['status']} · {len(snapshot['queue'])} · "
                     f"{len(snapshot['approvals'])} · {tail}")

            def matches():
                assert app.poll() is None, ("订阅窗口提前退出", app.returncode, title)
                return win32gui.GetWindowText(handle) == title

            wait_for(matches, f"等待订阅窗口标题 {title!r}")

        def click(label):
            control(label).invoke()

        yield check_title, click, control


def check_search(yi, slug, keyword, expected, *options):
    rows = yi("session", "read", slug, "--search", keyword, *options)
    actual = [(row["role"], row["text"]) for row in rows]
    assert actual == expected, (slug, keyword, expected, rows)


def check_watch(fixture, run, yi, prompts, cli, env, start_app=None):
    headless = start_app is not None
    status = yi("status")
    assert status["background"] is headless, status
    capabilities = yi("catalog")["capabilities"]
    assert capabilities["session_watch"] and capabilities["session_steer_turn"], capabilities
    assert capabilities["session_open"] is not headless, capabilities
    code, error = run("session", "watch", "missing-session-id")
    assert code != 0 and error["ok"] is False and "找不到指定会话" in error["error"], error
    slug = yi("session", "new", "scratch", "--agent", "antigravity", "--name", "订阅验收", "--wait")["session_id"]
    stream_gate = fixture / "continue-stream"
    queue_gate = fixture / "continue-queue"
    stream_gate.unlink(missing_ok=True)
    queue_gate.unlink(missing_ok=True)

    def send(text):
        return yi("session", "send", slug, "--text", text)["message_id"]

    def reply(message, state, timeout="8"):
        result = yi("session", "wait", slug, message, "--timeout", timeout)
        assert result["state"] == state and result["message_id"] == message, result
        return result

    def messages(snapshot):
        return [(item["role"], item["text"]) for item in snapshot["messages"]]

    front = "流式前段 · "
    back = "流式后段 · "
    intro = "订阅窗口标题只保留最后十六个字符🌏"
    expected = [("user", intro), ("assistant", front), ("assistant", back + intro)]
    try:
        with (
            watch_session(cli, env, slug) as read,
            watch_window(start_app, slug, fixture.parent / "app.log") as (check_title, click, _),
        ):
            initial = read("首次订阅")
            assert initial["name"] == "订阅验收" and initial["status"] == "ready", initial
            assert not any(initial[key] for key in ("messages", "queue", "approvals", "questions", "active_messages")), initial
            check_title(initial)
            previous = send(intro)
            done = read("首轮完成", lambda s: s["status"] in ("ready", "unread") and messages(s) == expected)
            check_title(done)

            approval = send("取消审批")
            expected.append(("user", "取消审批"))
            pending = read("待审批", lambda s: s["status"] == "awaiting_approval")
            assert pending["active_messages"] == [approval] and messages(pending) == expected, pending
            request, = pending["approvals"]
            uuid.UUID(request["id"])
            assert request["tool_call"]["title"] == "写入合成文件" and request["options"], request
            assert pending["approvals"] == yi("session", "show", slug)["approvals"], pending
            check_title(pending)
            code, stale = run("session", "cancel", slug, "--message", previous)
            assert code != 0 and "已离开当前轮" in stale["error"], stale
            reply(approval, "awaiting_approval", "0")
            first = send("合成流式回复")
            queued = read("审批期间入队", lambda s: s["queue"])
            assert queued["queue"][0]["id"] == first and queued["approvals"] == pending["approvals"], queued
            check_title(queued)
            if click:
                click("取消当前轮")
            else:
                yi("session", "cancel", slug, "--message", approval)
            reply(approval, "cancelled")
            cleared = read("审批清除", lambda s: not s["approvals"] and not s["active_messages"])
            assert cleared["status"] == yi("session", "show", slug)["status"], cleared
            check_title(cleared)

            reply(first, "queued", "0")
            if click:
                click("恢复队列")
            else:
                yi("session", "resume", slug)
            expected.extend([("user", "合成流式回复"), ("assistant", front)])
            streaming = read("流式前段", lambda s: messages(s) == expected)
            assert streaming["status"] == "running" and streaming["active_messages"] == [first], streaming
            assert not streaming["queue"] and not streaming["approvals"], streaming
            check_search(yi, slug, "十六个字符", [("user", intro), ("assistant", back + intro)])
            check_search(yi, slug, "十六个字符", [("assistant", back + intro)], "--limit", "1")
            check_search(yi, slug, "流式前段", [("assistant", front)] * 2)
            check_search(yi, slug, "后段 · 合成", [])
            check_title(streaming)
            with watch_session(cli, env, slug) as joined:
                assert joined("中途加入") == streaming
                probe = send("将移除的消息")
                queued = read("临时消息入队", lambda s: s["queue"])
                assert [item["id"] for item in queued["queue"]] == [probe], queued
                assert joined("中途加入后收到队列更新") == queued
                check_title(queued)
            if click:
                click("移除")
            else:
                yi("session", "dequeue", slug, probe)
            restored = read("另一订阅者退出后移除消息", lambda s: not s["queue"])
            assert restored == streaming, restored
            check_title(restored)
            second = send("队列等待")
            queued = read("消息入队", lambda s: s["queue"])
            item, = queued["queue"]
            assert item["id"] == second and item["text"] == "队列等待", queued
            assert queued["active_messages"] == [first] and messages(queued) == expected, queued
            check_title(queued)
            assert yi("status")["background"] is headless

        # 所有订阅者都已退出，再放行当前轮。下一轮停在第二个 gate，便于核对原消息 ID。
        reply(first, "running", "0")
        reply(second, "queued", "0")
        stream_gate.touch()
        assert reply(first, "completed")["replies"] == [front, back + "合成流式回复"]
        wait_for(lambda: prompts(slug)[-1:] == ["队列等待"], "订阅退出后队列未推进")
        reply(second, "running", "0")
        expected.extend([("assistant", back + "合成流式回复"), ("user", "队列等待"), ("assistant", front)])
        with watch_session(cli, env, slug) as read:
            resumed = read("重新订阅排队中的下一轮", lambda s: messages(s) == expected)
            assert resumed["active_messages"] == [second] and resumed["status"] == "running", resumed
            assert not resumed["queue"] and not resumed["approvals"], resumed
            queue_gate.touch()
            expected.append(("assistant", back + "队列等待"))
            final = read("排队消息完成", lambda s: s["status"] in ("ready", "unread") and messages(s) == expected)
            assert not final["queue"] and not final["approvals"] and not final["active_messages"], final
            assert final["status"] == yi("session", "show", slug)["status"], final
            assert reply(second, "completed")["replies"] == [front, back + "队列等待"]
            check_search(yi, slug, "流式前段", [("assistant", front)] * 3)
            check_search(yi, slug, "后段 · 合成", [("assistant", back + "合成流式回复")])
        trace = prompts(slug)
        assert trace == [intro, "取消审批", "合成流式回复", "队列等待"], trace
        assert yi("status")["background"] is headless
    finally:
        stream_gate.touch()
        queue_gate.touch()
    print(("无窗口宿主和订阅窗口" if headless else "桌面宿主") + "的会话订阅验收通过。", flush=True)


def check_watch_main_chat(fixture, yi, history, prompts, cli, env, start_app, engine):
    import win32api
    import win32con
    import win32event

    new = ("session", "new", "scratch", "--agent", "antigravity", "--wait", "--name")
    other = yi(*new, "主聊天切换验收")["session_id"]
    slug = yi(*new, "主聊天订阅验收")["session_id"]
    log = fixture.parent / "app.log"
    stream_gate = fixture / "continue-stream"
    queue_gate = fixture / "continue-queue"
    stream_gate.unlink(missing_ok=True)
    queue_gate.unlink(missing_ok=True)
    front = "流式前段 · "
    back = "流式后段 · "
    approval_text = "拒绝写入"
    first_text = "合成流式回复"
    queued_text = "队列等待"

    def send(text):
        return yi("session", "send", slug, "--text", text)["message_id"]

    def reply(message, state, timeout="8"):
        result = yi("session", "wait", slug, message, "--timeout", timeout)
        assert result["state"] == state and result["message_id"] == message, result
        return result

    def check_continuity():
        assert engine.poll() is None, ("yi serve 提前退出", engine.pid, engine.returncode)
        for handle, process_id in ((worker, worker_pid), (acp, pid)):
            assert win32event.WaitForSingleObject(handle, 0) == win32event.WAIT_TIMEOUT, ("会话进程提前退出", process_id)
        status = yi("status")
        assert status["background"] is True, status

    def streaming(snapshot, message):
        return (snapshot["status"] == "running" and snapshot["active_messages"] == [message]
                and snapshot["messages"] and snapshot["messages"][-1]["text"] == front)

    pid, = {event["pid"] for event in history(slug)}
    worker_pid, = [event["worker_pid"] for event in history(slug) if "start" in event]
    assert worker_pid != engine.pid
    worker = win32api.OpenProcess(win32con.SYNCHRONIZE, False, worker_pid)
    acp = win32api.OpenProcess(win32con.SYNCHRONIZE, False, pid)
    try:
        check_continuity()
        with watch_session(cli, env, slug) as read:
            with watch_window(start_app, slug, log, main_chat=True) as (check_title, click, control):
                initial = read("主聊天首次订阅")
                assert initial["status"] == "ready", initial
                assert not initial["messages"] and not initial["approvals"] and not initial["queue"], initial
                check_title(initial)
                check_continuity()

                def enter(text):
                    field = control("聊天消息", "Edit")
                    field.set_edit_text(text)
                    wait_for(lambda: field.get_value() == text, "主聊天输入")

                enter("切换时保留此草稿")
                click("主聊天切换验收")
                wait_for(lambda: control("聊天消息", "Edit").get_value() == "", "会话草稿隔离")
                click("主聊天订阅验收")
                wait_for(lambda: control("聊天消息", "Edit").get_value() == "切换时保留此草稿", "切回后恢复草稿")
                check_title(initial)
                assert not prompts(other)
                approval = send(approval_text)
                pending = read("主聊天待审批", lambda s: s["status"] == "awaiting_approval"
                               and s["active_messages"] == [approval] and s["approvals"])
                request, = pending["approvals"]
                assert request["tool_call"]["title"] == "写入合成文件", request
                check_title(pending)
                click("拒绝一次")
                assert reply(approval, "completed")["replies"] == ["模拟拒绝完成"]

                first = send(first_text)
                partial = read("主聊天流式前段", lambda s: streaming(s, first))
                assert not partial["queue"] and not partial["approvals"], partial
                check_title(partial)
                control(front, "Document")
                enter(queued_text)
                click("加入队列")
                queued = read("主聊天消息入队", lambda s: s["queue"])
                item, = queued["queue"]
                second = item["id"]
                wait_for(lambda: control("聊天消息", "Edit").get_value() == "", "发送成功后清除草稿")
                assert item["text"] == queued_text and second != first, queued
                assert streaming(queued, first), queued
                check_title(queued)

            check_continuity()
            reply(first, "running", "0")
            reply(second, "queued", "0")
            # 首次关窗后才放行当前轮，让排队轮次在重开前启动。
            stream_gate.touch()
            assert reply(first, "completed")["replies"] == [front, back + first_text]
            resumed = read("主聊天关窗后队列推进", lambda s: streaming(s, second))
            assert not resumed["queue"] and not resumed["approvals"], resumed
            check_continuity()

            with watch_window(start_app, slug, log, main_chat=True, latest=True) as (check_title, _, _):
                check_title(resumed)
                check_continuity()

            check_continuity()
            queue_gate.touch()
            assert reply(second, "completed")["replies"] == [front, back + queued_text]
            done = read("主聊天再次关窗后排队轮次完成", lambda s: s["status"] in ("ready", "unread")
                        and s["messages"] and s["messages"][-1]["text"] == back + queued_text)
            assert not done["queue"] and not done["approvals"] and not done["active_messages"], done

        check_continuity()
        events = history(slug)
        assert {event["pid"] for event in events} == {pid}, events
        trace = prompts(slug)
        assert trace == [approval_text, first_text, queued_text], trace
    finally:
        acp.Close()
        worker.Close()
        stream_gate.touch()
        queue_gate.touch()
    print("主聊天切换、草稿、审批、入队、关窗后宿主与 Worker 及模拟 ACP 连续运行、队列推进及重开验收通过。", flush=True)


def check_watch_queue(root, run, yi, prompts, cli, env, start_app, *, headless):
    assert yi("status")["background"] is headless
    slug = yi("session", "new", "scratch", "--agent", "antigravity", "--name", "主聊天队列验收", "--wait")["session_id"]
    prefix = f"主聊天 · yi-code · 会话 · {slug}"
    approval_text, original_text = "拒绝写入", "插话验收"
    rejected_text, race_text, finish_text = "拒绝这条插话", "插话内容", "插话后完成"
    first_text, second_text = "剩余队列甲", "剩余队列乙"

    def send(text):
        return yi("session", "send", slug, "--text", text)["message_id"]

    def reply(message, state, timeout="8"):
        result = yi("session", "wait", slug, message, "--timeout", timeout)
        assert result["message_id"] == message and result["state"] == state, result
        return result

    def queue_ids(snapshot):
        return [item["id"] for item in snapshot["queue"]]

    def check_state(snapshot):
        detail = yi("session", "show", slug)
        row = next(item for item in yi("session", "list") if item["id"] == slug)
        for field in ("active_turn_id", "can_steer", "unread"):
            assert detail[field] == row[field] == snapshot[field], (field, detail, row, snapshot)

    def queue_button(index):
        return f"待发消息操作 · 第 {index} 条"

    def queued_action(index, action):
        menu_click(window.handle, control(queue_button(index)))
        menu_click(window.handle, control(action, "MenuItem"))

    def check_queue(snapshot):
        check_state(snapshot)
        queue = control("待发消息", "Group")
        expected = [queue_button(index) for index in range(1, len(snapshot["queue"]) + 1)]

        def buttons_match():
            names = [item.window_text() for item in queue.descendants(control_type="Button")]
            return [name for name in names if name.startswith("待发消息操作 · ")] == expected

        wait_for(buttons_match, f"主聊天队列按钮应为 {expected}")
        for index, label in enumerate(expected, 1):
            menu_click(window.handle, control(label))
            remove = control("移出队列", "MenuItem")
            # control 会等待控件启用，禁用的菜单项需直接通过 UIA 检查。
            for action, enabled in (("移到队首", index > 1), ("插入当前轮", snapshot["can_steer"])):
                item = window.child_window(title=action, control_type="MenuItem")
                item.wait("exists", timeout=8)
                assert item.is_enabled() == enabled, (label, action, enabled, snapshot)
            menu_click(window.handle, control("聊天消息", "Edit"))
            remove.wait_not("exists", timeout=8)

    with watch_session(cli, env, slug) as read:
        with session_window(start_app, root / "app.log", prefix, "--connect", slug) as (_, window, control):
            assert read("队列验收初始快照")["can_steer"] is False
            approval = send(approval_text)
            read("等待审批轮", lambda s: s["status"] == "awaiting_approval")
            original = send(original_text)
            first = send(first_text)
            pending = read("审批期间入队", lambda s: queue_ids(s) == [original, first])
            assert pending["active_messages"] == [approval] and pending["can_steer"] is False, pending
            check_queue(pending)
            control("拒绝一次").invoke()
            reply(approval, "completed")
            active = read("原轮开始", lambda s: s["active_messages"] == [original])
            assert active["can_steer"] is True, active

            second = send(second_text)
            rejected = send(rejected_text)
            read("三条消息入队", lambda s: queue_ids(s) == [first, second, rejected])
            moved = yi("session", "move-to-front", slug, second)
            assert moved["message_id"] == second, moved
            reordered = read("CLI 置顶", lambda s: queue_ids(s) == [second, first, rejected])
            check_queue(reordered)
            queued_action(3, "移到队首")
            read("主聊天置顶", lambda s: queue_ids(s) == [rejected, second, first])

            queue = yi("session", "queue", slug)
            assert [item["id"] for item in queue] == [rejected, second, first], queue
            code, stale = run("session", "steer", slug, first, "--turn", approval)
            assert code != 0 and stale["ok"] is False and stale["code"] == "stale_turn", stale
            unchanged = yi("session", "queue", slug)
            assert unchanged == queue, (queue, unchanged)
            reply(first, "queued", "0")

            submitted = yi("session", "steer", slug, rejected, "--turn", original)
            assert submitted["accepted"] and submitted["message_id"] == rejected, submitted
            failed = reply(rejected, "failed")
            assert failed["steered"] and not failed["replies"] and "模拟插话未接受" in failed["error"], failed
            declined = read("拒绝插话并出队", lambda s: queue_ids(s) == [second, first]
                            and "插话未确认" in (s["error"] or ""))
            assert declined["active_messages"] == [original] and declined["can_steer"] is True, declined
            code, result = run("session", "cancel", slug, "--message", rejected)
            assert code != 0 and "已离开当前轮" in result["error"], result
            window.child_window(title_re=".*插话未确认.*", found_index=0).wait("visible", timeout=8)

        # 主聊天关窗后再入队，重开时从宿主恢复队列和原轮。
        finisher = send(finish_text)
        remaining = [second, first, finisher]
        queued = read("关窗后继续入队", lambda s: queue_ids(s) == remaining)
        assert queued["active_messages"] == [original] and queued["can_steer"] is True, queued
        with session_window(start_app, root / "app.log", prefix, "--connect", slug) as (_, window, control):
            check_queue(queued)
            raced = send(race_text)
            read("并发插话前入队", lambda s: queue_ids(s) == [*remaining, raced])
            barrier = Barrier(2, timeout=8)

            def claim():
                barrier.wait()
                return run("session", "steer", slug, raced, "--turn", original)

            with ThreadPoolExecutor(max_workers=2) as pool:
                claims = [pool.submit(claim) for _ in range(2)]
                outcomes = [claim.result() for claim in claims]
            accepted, = [body for code, body in outcomes if code == 0]
            denied, = [body for code, body in outcomes if code != 0]
            assert accepted["ok"] and accepted["result"]["accepted"] and accepted["result"]["message_id"] == raced, outcomes
            assert denied["ok"] is False and "消息已发出或移除" in denied["error"], outcomes
            shared_turn = read("并发 CLI 插话只出队一次", lambda s: queue_ids(s) == remaining
                               and s["active_messages"] == [original, raced])
            assert shared_turn["can_steer"] is True, shared_turn

            check_queue(shared_turn)
            queued_action(3, "插入当前轮")
            shared = reply(finisher, "completed")
            assert shared["steered"] and "模拟收到插话" in "".join(shared["replies"]), shared
            for message in (original, raced):
                result = reply(message, "completed", "0")
                assert result["steered"] is (message == raced) and result["replies"] == shared["replies"], result
            assert reply(rejected, "failed", "0") == failed

        for message, text in ((second, second_text), (first, first_text)):
            result = reply(message, "completed")
            assert result["steered"] is False and result["replies"][-1] == "流式后段 · " + text, result
        done = read("剩余队列发送完成", lambda s: not s["queue"] and not s["active_messages"]
                    and s["messages"][-1]["text"] == "流式后段 · " + first_text)
        assert done["can_steer"] is False and not yi("session", "queue", slug), done

    trace = prompts(slug)
    assert trace == [approval_text, original_text, rejected_text, race_text, finish_text, second_text, first_text], trace
    assert yi("status")["background"] is headless
    print(("无窗口宿主" if headless else "桌面宿主") + "的 CLI 与主聊天队列置顶、插话、并发及重开验收通过。", flush=True)


def check_watch_archive(root, run, yi, cli, env, start_app, *, headless):
    import win32gui

    assert yi("status")["background"] is headless
    host = "无窗口宿主" if headless else "桌面宿主"
    name = f"归档验收 · {host}"
    remaining_name = f"归档验收备用会话 · {host}"

    def create(label):
        created = yi("session", "new", "scratch", "--agent", "antigravity", "--name", label,
                     "--standalone", "--wait", "--text", "归档验收首轮")
        slug = created["session_id"]
        reply = yi("session", "wait", slug, created["message_id"], "--timeout", "8")
        assert reply["state"] == "completed", reply
        return slug

    remaining = create(remaining_name)
    slug = create(name)
    attachment = root / f"归档验收附件 · {host}.txt"
    attachment.write_text("归档验收附件", encoding="utf-8")
    draft = "外部归档并刷新后保留此草稿"
    prefix = "主聊天 · yi-code · 会话 · "
    with session_window(start_app, root / "app.log", prefix + slug, "--connect", slug) as (app, window, control):
        handle = window.handle
        archive = window.child_window(title="归档会话", control_type="MenuItem")
        active_row = window.child_window(auto_id=f"conversation-{slug}", control_type="Button")
        archives = window.child_window(title_re=r"^已归档（[0-9]+）$", control_type="Button")
        restore_label = f"重新打开 · {name}"
        restore_row = window.child_window(title=restore_label, control_type="Button")
        draft_error = "有未发送的草稿或附件"

        def selected(session):
            title = f"{prefix}{session} · "
            wait_for(lambda: win32gui.GetWindowText(handle).startswith(title), f"主聊天未选中会话 {session}")

        def composer():
            return control("聊天消息", "Edit")

        def archive_active():
            selected(slug)
            active_row.wait("exists enabled", timeout=8)
            menu_click(handle, active_row, right=True)
            archive.wait("exists enabled", timeout=8)
            assert sum(item.window_text() == "归档会话" for item in window.descendants(control_type="MenuItem")) == 1
            menu_click(handle, archive)
            archive.wait_not("exists", timeout=8)

        def rejected(reason):
            notice = window.child_window(title_re=f".*{reason}.*", found_index=0)
            notice.wait_not("exists", timeout=8)
            archive_active()
            notice.wait("visible", timeout=8)
            selected(slug)
            session = yi("session", "show", slug)
            assert session["status"] != "archived", session

        def open_archived(label=restore_label):
            archives.wait("exists enabled", timeout=8)
            archives.invoke()
            control("搜索已归档会话", "Edit")
            archive.wait_not("exists", timeout=8)
            assert not window.child_window(title=f"重新打开 · {remaining_name}", control_type="Button").exists(timeout=.2)
            return control(label)

        def restore():
            open_archived().invoke()
            selected(slug)
            window.child_window(title="关闭弹窗", control_type="Button").wait_not("exists", timeout=8)
            restore_row.wait_not("exists", timeout=8)
            control(name)
            session = yi("session", "show", slug)
            assert session["status"] != "archived", session

        control(name)
        control(remaining_name)
        with watch_session(cli, env, slug) as read:
            message = yi("session", "send", slug, "--text", "拒绝写入")["message_id"]
            read("归档验收等待审批", lambda s: s["status"] == "awaiting_approval"
                 and s["active_messages"] == [message])
            rejected("有待审批操作")
            control("拒绝一次").invoke()
            reply = yi("session", "wait", slug, message, "--timeout", "8")
            assert reply["state"] == "completed", reply
            read("归档验收审批结束", lambda s: s["status"] in ("ready", "unread")
                 and not s["active_messages"] and not s["approvals"])

        assert composer().get_value() == ""
        pick_watch_attachments(app.pid, control("添加附件"), [attachment])
        remove = control(f"移除附件 · {attachment.name}")
        rejected(draft_error)
        remove.invoke()
        remove.wait_not("exists", timeout=8)

        archive_active()
        selected(remaining)
        active_row.wait_not("exists", timeout=8)
        control(remaining_name)
        session = yi("session", "show", slug)
        assert session["status"] == "archived", session
        open_archived()
        selected(remaining)
        control("关闭弹窗").invoke()
        restore_row.wait_not("exists", timeout=8)
        control(remaining_name)
        selected(remaining)
        restore()

        composer().set_edit_text(draft)
        wait_for(lambda: composer().get_value() == draft, "归档验收草稿未填入")
        rejected(draft_error)
        pick_watch_attachments(app.pid, control("添加附件"), [attachment])
        remove.wait("exists enabled", timeout=8)
        assert composer().get_value() == draft

        code, body = run("session", "archive", slug)
        assert code == 0 and body["ok"] and body["result"] == {"archived": [slug], "skipped": []}, body
        # 工作台应通过目录订阅收到另一客户端的归档操作。
        selected(remaining)
        active_row.wait_not("exists", timeout=8)
        wait_for(lambda: composer().get_value() == "", "外部归档刷新后草稿进入了其他会话")
        window.child_window(title_re="^移除附件 ", control_type="Button", found_index=0).wait_not("exists", timeout=8)
        restore()
        wait_for(lambda: composer().get_value() == draft, "恢复后未找回原会话草稿")
        remove.wait("exists enabled", timeout=8)

        helper_name = f"恢复清理验收 · {host}"
        helper = yi("session", "new", "scratch", "--agent", "antigravity", "--name", helper_name,
                    "--text", "生成协助结果", sender=slug)["session_id"]
        wait_for(lambda: yi("session", "show", helper)["status"] == "archived", "助手未自动归档")
        # Windows 打开的文件会阻止删除。恢复成功后应提示清理失败，避免客户端重复恢复。
        result_file = Path(env["YI_CODE_DATA_DIR"]) / "library" / "helper-results" / f"{helper}.json"
        with result_file.open("rb"):
            open_archived(f"重新打开 · {helper_name}").invoke()
            selected(helper)
            window.child_window(title_re=".*会话已恢复，清理协助结果失败.*", found_index=0).wait("visible", timeout=8)
        restored = yi("session", "show", helper)
        assert restored["status"] != "archived" and restored["helper_for"] is None, restored
        assert run("session", "restore", helper)[0] != 0

    assert yi("status")["background"] is headless
    print(f"{host}的主聊天归档、恢复、忙碌和草稿附件阻止及外部刷新验收通过。", flush=True)


def menu_click(handle, item, *, right=False):
    import win32api
    import win32con
    import win32gui

    # 使用 UIA 定位菜单元素，直接向隔离桌面的窗口投递鼠标消息。
    time.sleep(.25)
    center = item.rectangle().mid_point()
    pos = win32api.MAKELONG(*win32gui.ScreenToClient(handle, (center.x, center.y)))
    win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, pos)
    if right:
        win32gui.SendMessage(handle, win32con.WM_RBUTTONDOWN, win32con.MK_RBUTTON, pos)
        win32gui.SendMessage(handle, win32con.WM_RBUTTONUP, 0, pos)
    else:
        win32gui.SendMessage(handle, win32con.WM_LBUTTONDOWN, win32con.MK_LBUTTON, pos)
        win32gui.SendMessage(handle, win32con.WM_LBUTTONUP, 0, pos)


def check_watch_workspaces(root, yi, start_app):
    project = root / "客户端项目"
    project.mkdir()
    yi("project", "add", str(project))
    with session_window(start_app, root / "app.log", "yi-code · 主聊天", "--connect") as (_, window, control):
        def edit(current, action, name, submit):
            menu_click(window.handle, control(current), right=True)
            menu_click(window.handle, control(action, "MenuItem"))
            field = control("工作区名称", "Edit")
            field.set_edit_text(name)
            wait_for(lambda: field.get_value() == name, "工作区名称未写入")
            control(submit).invoke()
            field.wait_not("exists", timeout=8)
            control("工作区 · " + name)
            entry, = [row for row in yi("workspace", "list") if row["name"] == name]
            return entry["id"]

        search = control("搜索", "Edit")
        search.set_edit_text(project.name)
        wait_for(lambda: search.get_value() == project.name, "未按项目名称过滤侧栏")
        wid = edit("项目 · 客户端项目", "新建工作区", "测试工作区", "创建工作区")
        control("工作区 · 测试工作区").invoke()
        control("新建会话（Ctrl+N）")
        assert edit("工作区 · 测试工作区", "编辑工作区", "测试改名", "保存修改") == wid
        window.child_window(title="工作区 · 测试工作区", control_type="Button").wait_not("exists", timeout=8)
        assert yi("status")["workspace_id"] == wid
    yi("workspace", "delete", wid, "--confirm")
    print("主聊天客户端通过独立引擎新建、切换、重命名工作区通过。", flush=True)


def check_watch_main_chat_config(fixture, yi, cli, env, start_app, open_app):

    defaults = fixture / "bot-defaults"
    defaults.touch()
    try:
        created = yi("session", "new", "scratch", "--agent", "antigravity", "--name", "主聊天配置验收", "--wait")
    finally:
        defaults.unlink()
    slug = created["session_id"]

    initial = {"test-provider": "fast", "thought_level": "low", "speed": "default", "mode": "ask"}

    def current_config():
        return {slot["key"]: slot["current"] for slot in yi("session", "show", slug)["config"]}

    def check_initial():
        actual = current_config()
        assert actual == initial, actual

    changes = (
        ("模拟深度", "MenuItem", "test-provider", "deep"),
        ("思考程度 · high", "TabItem", "thought_level", "high"),
        ("速度模式 · priority", "TabItem", "speed", "priority"),
    )
    prefix = f"主聊天 · yi-code · 会话 · {slug}"
    with session_window(start_app, fixture.parent / "app.log", prefix, "--connect", slug) as (_, window, control):
        handle = window.handle

        def selector(config, *, enabled=True):
            model = {"fast": "模拟快速", "deep": "模拟深度"}[config["test-provider"]]
            label = (f"选择模型 · Antigravity · {model} · 思考：{config['thought_level']}"
                     f" · 速度：{config['speed']}")
            if enabled:
                return control(label)
            button = window.child_window(title=label, control_type="Button")
            button.wait("visible", timeout=8)
            button.wait_not("enabled", timeout=8)
            assert button.is_visible(), label

        def choose(config, choice, kind):
            trigger = selector(config)
            if not window.child_window(title="搜索模型", control_type="Edit").exists(timeout=.3):
                menu_click(handle, trigger)
            menu_click(handle, control(choice, kind))

        check_initial()
        expected = initial.copy()
        for choice, kind, key, value in changes:
            choose(expected, choice, kind)
            expected[key] = value
            wait_for(lambda: current_config() == expected, f"session show 未更新 {key}={value}")
            selector(expected)

        updated = yi("session", "config", slug, "--model", "fast", "--effort", "low", "--speed", "default")
        assert updated["accepted"] and updated["session_id"] == slug, updated
        selector(initial)
        check_initial()

        choose(initial, "模拟受限", "MenuItem")
        window.child_window(title_re=".*切换模型失败（错误码 -32602）.*", found_index=0).wait("visible", timeout=8)
        selector(initial)
        check_initial()

        # 模拟 ACP 在流式回复中主动切换模型，客户端应显示新值并保持禁用。
        stream_gate = fixture / "hold-scroll"
        stream_gate.touch()
        try:
            with watch_session(cli, env, slug) as read:
                before = read("初始配置")
                assert before["configurable"] and before["config_revision"] > 0, before
                message = yi("session", "send", slug, "--text", "滚动验收")["message_id"]
                busy = read("运行时切换模型", lambda s: s["config_revision"] != before["config_revision"])
                assert busy["active_messages"] == [message] and not busy["configurable"], busy
                assert "config" not in busy, busy
                runtime = {**initial, "test-provider": "deep"}
                selector(runtime, enabled=False)
        finally:
            stream_gate.unlink()
        reply = yi("session", "wait", slug, message, "--timeout", "8")
        assert reply["state"] == "completed", reply
        selector(runtime)

        # 完整工作台接管时保留客户端，通过新宿主修改配置并等待客户端自动重连。
        open_app()
        updated = yi("session", "config", slug, "--model", "fast", "--speed", "priority")
        assert updated["accepted"], updated
        choose({**initial, "speed": "priority"}, "思考程度 · high", "TabItem")
        selector({**expected, "test-provider": "fast"})
        assert current_config() == {**expected, "test-provider": "fast"}

    print("主聊天配置双向同步、拒绝后保留实际配置、忙碌禁用及桌面接管后重连验收通过。", flush=True)


def pick_watch_attachments(pid, open_picker, paths):
    import win32con
    import win32gui
    import win32process

    def find_dialog():
        dialogs = []

        def inspect(hwnd, _):
            if (win32process.GetWindowThreadProcessId(hwnd)[1] == pid and win32gui.IsWindowVisible(hwnd)
                    and win32gui.GetClassName(hwnd) == "#32770"):
                dialogs.append(hwnd)
            return True

        win32gui.EnumWindows(inspect, None)
        assert len(dialogs) <= 1, ("附件选择框不唯一", dialogs)
        return next(iter(dialogs), None)

    assert not find_dialog(), "添加附件前已有原生对话框"
    open_picker.invoke()
    dialog = wait_for(find_dialog, "未打开原生附件选择框")

    def filename_edit():
        fields = []

        def inspect(hwnd, _):
            if win32gui.GetClassName(hwnd) == "Edit":
                parent = win32gui.GetParent(hwnd)
                while parent and parent != dialog:
                    # 通用文件对话框的文件名组合框为 cmb13。
                    if win32gui.GetDlgCtrlID(parent) == 1148:
                        fields.append(hwnd)
                        break
                    parent = win32gui.GetParent(parent)
            return True

        win32gui.EnumChildWindows(dialog, inspect, None)
        return next(iter(fields), None)

    try:
        edit = wait_for(filename_edit, "未找到文件名输入框")
        names = " ".join(f'"{path}"' for path in paths)
        _, written = win32gui.SendMessageTimeout(edit, win32con.WM_SETTEXT, 0, names, win32con.SMTO_ABORTIFHUNG, 3000)
        assert written, "无法填入原生附件选择框的文件名"
        confirm = win32gui.GetDlgItem(dialog, win32con.IDOK)
        # 向对话框发送 IDOK 的 BN_CLICKED，避免依赖桌面激活状态。
        win32gui.PostMessage(dialog, win32con.WM_COMMAND, win32con.IDOK, confirm)
        wait_for(lambda: not win32gui.IsWindow(dialog), "原生附件选择框未确认")
    finally:
        if win32gui.IsWindow(dialog):
            win32gui.PostMessage(dialog, win32con.WM_CLOSE, 0, 0)


def check_watch_main_chat_actions(root, yi, history, cli, env, start_app):
    from urllib.parse import urlsplit
    from urllib.request import url2pathname

    import win32gui

    catalog = yi("catalog")
    scratch, = [item["id"] for item in catalog["workspaces"] if item["scratch"]]
    assert [item["agent"] for item in catalog["providers"] if item["enabled"]] == ["antigravity"], catalog
    assert not yi("session", "list", "--archived"), "启动主聊天前应无任何会话"
    assert yi("status")["background"] is True

    attachments = {
        "验收 说明.txt": "模拟附件一".encode("utf-8"),
        "验收 指南.md": "模拟附件二".encode("utf-8"),
    }
    for name, content in attachments.items():
        (root / name).write_bytes(content)
    sent_text = "验收附件 · 主聊天多选"
    hit = "已收到附件消息"
    keyword = "收到附件"
    fillers = [f"主聊天历史填充 {index}" for index in range(1, 11)]

    with session_window(start_app, root / "app.log", "yi-code · 主聊天", "--connect") as (app, window, control):
        new_chat = window.child_window(auto_id="new-conversation", control_type="Button")
        new_chat.wait("exists enabled", timeout=8)
        new_chat.invoke()
        session, = wait_for(lambda: yi("session", "list", "--archived"), "主聊天未直接创建会话")
        slug = session["id"]
        assert session["workspace_id"] == scratch and session["agent"] == "Antigravity", session
        prefix = f"主聊天 · yi-code · 会话 · {slug} · "
        handle = window.handle
        wait_for(lambda: win32gui.GetWindowText(handle).startswith(prefix), "主聊天未选中新会话")
        control(session["name"])

        with watch_session(cli, env, slug) as read:
            ready = read("新会话就绪", lambda s: s["status"] == "ready")
            assert not ready["messages"] and not ready["queue"], ready
            pick_watch_attachments(app.pid, control("添加附件"), [root / name for name in attachments])
            remove_buttons = [control(f"移除附件 · {name}") for name in attachments]
            composer = control("聊天消息", "Edit")
            composer.set_edit_text(sent_text)
            wait_for(lambda: composer.get_value() == sent_text, "主聊天附件消息未填入")
            control("发送消息").invoke()
            sent = read("主聊天附件消息发送完成", lambda s: s["status"] in ("ready", "unread")
                        and s["messages"] and s["messages"][-1]["text"] == hit)
            assert not sent["queue"] and not sent["active_messages"], sent
            wait_for(lambda: composer.get_value() == "", "主聊天附件消息发送后未清除草稿")
            for button in remove_buttons:
                button.wait_not("exists", timeout=8)

            # 十轮至少产生二十条新消息，将附件回复移出订阅快照。
            for text in fillers:
                receipt = yi("session", "send", slug, "--text", text)
                result = yi("session", "wait", slug, receipt["message_id"], "--timeout", "8")
                assert result["state"] == "completed", result
            recent = read("主聊天历史填充完成", lambda s: s["status"] in ("ready", "unread")
                          and s["messages"] and s["messages"][-1]["text"] == "流式后段 · " + fillers[-1])
            assert all(keyword not in row["text"] for row in recent["messages"]), recent
            check_search(yi, slug, keyword, [("assistant", hit)])

            results = window.child_window(title="历史搜索结果", control_type="Group")
            results.wait_not("exists", timeout=8)
            control("搜索历史").invoke()
            search = control("搜索当前会话消息", "Edit")
            search.set_edit_text(keyword)
            wait_for(lambda: search.get_value() == keyword, "历史关键词未填入")
            results.child_window(title=hit, control_type="Document").wait("exists enabled", timeout=8)
            control("关闭搜索").invoke()
            search.wait_not("exists", timeout=8)
            results.wait_not("exists", timeout=8)
            control("搜索历史")

        prompts = [event["request"]["params"]["prompt"] for event in history(slug)
                   if event.get("request", {}).get("method") == "session/prompt"]
        assert len(prompts) == len(fillers) + 1, ("主聊天投递次数不符", prompts)
        sent_blocks, *filler_blocks = prompts
        assert [blocks[0]["text"] for blocks in filler_blocks] == fillers, prompts
        block, = sent_blocks
        assert block["type"] == "text", block
        body, separator, links = block["text"].partition("\n\n附件：\n")
        assert body == sent_text and separator, block
        directory = Path(env["YI_CODE_DATA_DIR"]) / "attachments"
        copies = {}
        for line in links.splitlines():
            label, separator, uri = line.partition("](<")
            assert label.startswith("- [") and separator and uri.endswith(">)"), line
            name = label[3:]
            assert name in attachments and name not in copies, line
            url = urlsplit(uri[:-2])
            assert url.scheme == "file", url
            copy = Path(url2pathname(url.path))
            assert copy.name == name and copy.is_relative_to(directory), copy
            copies[name] = copy.read_bytes()
        assert copies == attachments, copies
        assert [item["id"] for item in yi("session", "list", "--archived")] == [slug]
        assert yi("status")["background"] is True
    print("主聊天从空工作区新建并选中会话、原生多选附件单次投递、搜索快照之外的历史验收通过。", flush=True)


def check_watch_attachments(root, run, yi, history, env):
    from base64 import b64decode
    from io import BytesIO
    from urllib.parse import urlsplit
    from urllib.request import url2pathname
    from PIL import Image

    body = root / "消息 正文.md"
    document = root / "附件 说明.txt"
    picture = root / "示例 图片.png"
    image = Image.new("RGB", (3, 2), (31, 87, 161))
    image.save(picture)
    directory = Path(env["YI_CODE_DATA_DIR"]) / "attachments"
    before = set(directory.glob("*"))
    document.write_text("投递失败", encoding="utf-8")
    code, failure = run("session", "send", "missing-session-id", "--attach", document)
    assert code != 0 and "找不到指定会话" in failure["error"], failure
    assert set(directory.glob("*")) == before

    def send(command, text):
        body.write_bytes(text.encode("utf-8"))
        document.write_text("文件内容 · " + text, encoding="utf-8", newline="")
        receipt = yi(*command, "--file", body.name, "--attach", document.name, "--attach", picture.name, cwd=root)
        document.unlink()
        result = yi("session", "wait", receipt["session_id"], receipt["message_id"], "--timeout", "8")
        assert result["state"] == "completed" and result["replies"] == ["已收到附件消息"], result
        return receipt["session_id"]

    first = "验收附件 · 首轮\r\n保留正文和尾部空格  \n"
    second = "验收附件 · 续聊\n第二行 🌏"
    slug = send(("session", "new", "scratch", "--agent", "antigravity"), first)
    assert send(("session", "send", slug), second) == slug
    prompts = [event["request"]["params"]["prompt"] for event in history(slug)
               if event.get("request", {}).get("method") == "session/prompt"]
    for blocks, text in zip(prompts, (first, second), strict=True):
        content, inline = blocks
        prefix = f"{text}\n\n附件：\n- [{document.name}](<"
        assert content["type"] == "text" and content["text"].startswith(prefix) and content["text"].endswith(">)"), content
        uri = urlsplit(content["text"][len(prefix):-2])
        assert uri.scheme == "file", uri
        copy = Path(url2pathname(uri.path))
        assert copy.is_relative_to(directory), copy
        assert copy.name == document.name and copy.read_bytes() == ("文件内容 · " + text).encode("utf-8"), copy
        assert inline["type"] == "image" and inline["mimeType"] == "image/png", inline
        with Image.open(BytesIO(b64decode(inline["data"], validate=True))) as decoded:
            assert decoded.format == "PNG" and decoded.size == image.size
            assert decoded.convert("RGB").tobytes() == image.tobytes()
    receipt = yi("session", "send", slug, "--attach", picture)
    result = yi("session", "wait", slug, receipt["message_id"], "--timeout", "8")
    assert result["state"] == "completed" and result["replies"] == ["已收到附件消息"], result
    return slug


def check_question(question):
    assert set(question) == {"id", "source", "message", "fields"}, question
    assert question["source"] == "" and question["message"] == "请确认本次构建参数。", question
    fields = question["fields"]
    assert isinstance(fields, list) and len(fields) == 5, fields
    by_id = {field["id"]: field for field in fields}

    def field(key, label, required, kind):
        assert by_id[key] == {
            "id": key, "label": label, "description": None, "required": required, "kind": kind,
        }, by_id[key]

    field("channel", "发布渠道", True, {"Choice": {
        "options": [
            {"value": "stable", "label": "稳定版", "description": "面向正式环境"},
            {"value": "beta", "label": "试用版", "description": "先在测试环境验证"},
        ],
        "multiple": False, "other": None, "default": [], "min": None, "max": None,
    }})
    field("jobs", "并行任务数", True, {"Integer": {"default": None, "min": 1, "max": None}})
    field("targets", "目标平台", True, {"Choice": {
        "options": [{"value": name, "label": name, "description": None} for name in ("Windows", "Linux")],
        "multiple": True, "other": None, "default": [], "min": 1, "max": None,
    }})
    field("report", "生成报告", False, {"Toggle": {"default": None}})
    field("note", "备注", False, {"Text": {
        "secret": False, "default": "", "min": None, "max": None, "note": False,
    }})


def check_watch_inputs(root, run, yi, history, cli, env, start_app=None):
    sender = check_watch_attachments(root, run, yi, history, env)
    slug = yi("session", "new", "scratch", "--agent", "antigravity", "--wait")["session_id"]
    terminal = "普通终端"

    def check_show(snapshot):
        details = yi("session", "show", slug)
        for key in ("approvals", "questions"):
            assert details[key] == snapshot[key] and details["pending_" + key] == len(snapshot[key]), details

    def pending(text, state, key):
        message = yi("session", "send", slug, "--text", text)["message_id"]
        snapshot = read(text, lambda s: s["status"] == state and s["active_messages"] == [message])
        request, = snapshot[key]
        uuid.UUID(request["id"])
        check_show(snapshot)
        result = yi("session", "wait", slug, message, "--timeout", "0")
        assert result["state"] == state, result
        return message, snapshot, request

    def rejected(*args, sender=None, error=""):
        code, failure = run("session", *args, sender=sender)
        assert code != 0 and failure["ok"] is False and error in failure["error"], (args, failure)

    def complete(message, snapshot, command, reply, stdin=None):
        check_show(snapshot)
        accepted = yi("session", *command, stdin=stdin)
        assert accepted["accepted"] and accepted["request_id"] == command[2], accepted
        result = yi("session", "wait", slug, message, "--timeout", "8")
        assert result["state"] == "completed" and result["replies"] == [reply], result
        done = read(reply, lambda s: not s["active_messages"] and s["messages"][-1]["text"] == reply)
        assert not done["approvals"] and not done["questions"], done
        check_show(done)
        code, failure = run("session", *command, stdin=stdin)
        assert code != 0 and failure["ok"] is False, failure

    with watch_session(cli, env, slug) as read:
        initial = read("等待人工操作前的快照")
        assert not initial["approvals"] and not initial["questions"], initial
        check_show(initial)
        message, snapshot, approval = pending("允许写入", "awaiting_approval", "approvals")
        assert approval["tool_call"]["title"] == "写入合成文件", approval
        option, = [item["optionId"] for item in approval["options"] if item["kind"] == "allow_once"]
        approve = ("approve", slug, approval["id"], option)
        rejected(*approve, error="--confirm")
        rejected(*approve, "--confirm", sender=sender, error=terminal)
        rejected("approve", sender, approval["id"], option, "--confirm")
        rejected("approve", slug, message, option, "--confirm")
        rejected("approve", slug, approval["id"], "unknown-option", "--confirm")
        complete(message, snapshot, (*approve, "--confirm"), "模拟写入完成")
        outcomes = [event["request"]["result"]["outcome"] for event in history(slug)
                    if str(event.get("request", {}).get("id", "")).startswith("permission-")]
        assert outcomes == [{"outcome": "selected", "optionId": "fixture-allow"}], outcomes

        path = root / "构建 参数.json"
        values = {"channel": "stable", "jobs": 3, "targets": ["Windows", "Linux"], "report": False, "note": "仅测试"}
        message, snapshot, question = pending("回答表单", "awaiting_answer", "questions")
        check_question(question)
        answer = ("answer", slug, question["id"])
        rejected("answer", sender, question["id"], "--decline")
        rejected("answer", slug, message, "--cancel")
        for invalid, error in (
            ([values], "JSON 对象"),
            ({"channel": "stable"}, "jobs"),
            ({**values, "jobs": 0}, "jobs"),
            ({**values, "channel": "unknown"}, "channel"),
            ({**values, "targets": ["Windows", "Windows"]}, "targets"),
            ({**values, "report": {"Bool": False}}, "report"),
            ({**values, "extra": 1}, "extra"),
        ):
            path.write_text(json.dumps(invalid, ensure_ascii=False), encoding="utf-8")
            rejected(*answer, "--file", path, error=error)
            check_show(snapshot)
        path.write_text(json.dumps(values, ensure_ascii=False), encoding="utf-8")
        rejected(*answer, "--file", path, sender=sender, error=terminal)
        complete(message, snapshot, (*answer, "--file", path), "表单已提交")

        for text, flag, reply in (("跳过表单", "--decline", "表单已跳过"), ("仅取消提问", "--cancel", "提问已取消")):
            message, snapshot, question = pending(text, "awaiting_answer", "questions")
            check_question(question)
            command = ("answer", slug, question["id"], flag)
            rejected(*command, sender=sender, error=terminal)
            complete(message, snapshot, command, reply)
        answers = [event["answered"] for event in history(slug) if "answered" in event]
        assert answers == [{"action": "accept", "content": values}, {"action": "decline"}, {"action": "cancel"}], answers
        message, snapshot, question = pending("回答表单", "awaiting_answer", "questions")
        minimal = {"channel": "beta", "jobs": 1, "targets": ["Linux"]}
        complete(message, snapshot, ("answer", slug, question["id"], "--file", "-"), "表单已提交", json.dumps(minimal))
        answers.append({"action": "accept", "content": minimal})
        assert [event["answered"] for event in history(slug) if "answered" in event] == answers
        if start_app:
            with watch_window(start_app, slug, root / "app.log") as (check_title, click, control):
                message, snapshot, approval = pending("拒绝写入", "awaiting_approval", "approvals")
                check_title(snapshot)
                click("拒绝一次")
                read("独立窗口拒绝审批", lambda s: not s["active_messages"] and s["messages"][-1]["text"] == "模拟拒绝完成")
                message, snapshot, question = pending("回答表单", "awaiting_answer", "questions")
                check_title(snapshot)
                control("稳定版", "RadioButton").wrapper_object().iface_selection_item.Select()
                for name, value in (("并行任务数", "0"), ("备注", "仅测试")):
                    click("下一题")
                    edit = control(name, "Edit")
                    edit.set_edit_text(value)
                    wait_for(lambda: edit.get_value() == value, name)
                click("下一题")
                control("否", "RadioButton").wrapper_object().iface_selection_item.Select()
                click("下一题")
                for name in ("Windows", "Linux"):
                    item = control(name, "CheckBox")
                    item.wrapper_object().iface_toggle.Toggle()
                    wait_for(lambda: item.wrapper_object().iface_toggle.CurrentToggleState, name)
                click("提交答案")
                edit = control("并行任务数", "Edit")
                edit.set_edit_text("3")
                wait_for(lambda: edit.get_value() == "3", "更正数字")
                click("提交答案")
                read("独立窗口提交表单", lambda s: not s["active_messages"] and s["messages"][-1]["text"] == "表单已提交")
                assert [event["answered"] for event in history(slug) if "answered" in event] == answers + [answers[0]]
    print("附件与正文、人工审批、表单回答、跳过和取消提问验收通过。", flush=True)


def check_engine_management(project, data, run, yi):
    catalog = yi("catalog")
    assert catalog["capabilities"]["group_member_approve"] and not catalog["capabilities"]["terminal"]
    refreshed = yi("catalog", "--refresh")
    assert [row["agent"] for row in refreshed["providers"]] == [row["agent"] for row in catalog["providers"]]
    assert run("session", "watch", "missing")[1]["code"] == "session_not_found"
    assert run("workspace", "show", "missing")[1]["code"] == "workspace_not_found"
    assert yi("project", "add", str(project))["git"]
    area = yi("workspace", "create", str(project), "--name", "独立管理")
    wid = area["id"]
    assert yi("workspace", "edit", wid, "--name", "改名")["applied"]
    assert yi("workspace", "show", wid)["name"] == "改名"
    assert yi("workspace", "select", wid)["applied"]
    assert yi("git", "status", wid)["branch"] == "main"
    script = yi("script", "add", "--name", "版本", "--command", "git --version")["script"]
    assert yi("script", "update", script["id"], "--name", "更新")["script"]["name"] == "更新"
    assert yi("script", "show", "更新")["script"]["id"] == script["id"]
    assert yi("script", "delete", "更新")["deleted_id"] == script["id"]
    assert not yi("script", "list")["scripts"]
    defaults = yi("settings", "get")["chat_defaults"]
    assert yi("settings", "set", "default_thought_level", "high")["chat_defaults"]["default_thought_level"] == "high"
    yi("settings", "set", "default_thought_level", defaults["default_thought_level"])
    assert yi("provider", "enable", "pi")["enabled"]
    assert not yi("provider", "disable", "pi")["enabled"]
    saved = json.loads((data / "settings.json").read_text(encoding="utf-8"))
    assert saved["updates"]["channel"] == "local" and saved["chat_defaults"] == defaults
    assert saved["providers"]["antigravity"] and not saved["providers"]["pi"]
    group = yi("group", "create", wid, "--name", "审批验收", "--agent", "antigravity", "--member", "核对")
    gid, member = group["group_id"], group["member_id"]
    assert run("provider", "enable", "pi", sender=member)[1]["code"] == "forbidden"
    assert run("settings", "set", "default_full_access", "true", sender=member)[1]["code"] == "forbidden"
    sent = yi("group", "send", gid, "--text", "取消审批", "--to", member)
    wait = ("group", "wait", gid, sent["round_id"], "--timeout", "8")
    assert yi(*wait)["state"] == "awaiting_approval"
    request = yi("group", "member", "show", gid, member)["approvals"][0]["id"]
    approve = ("group", "member", "approve", gid, member, request, "fixture-reject")
    assert run(*approve)[0] != 0
    assert run(*approve, "--confirm", sender=member)[0] != 0
    assert run("workspace", "delete", wid, "--confirm")[0] != 0
    assert yi(*approve, "--confirm")["accepted"]
    assert yi(*wait)["state"] == "completed"
    assert run("workspace", "delete", wid)[0] != 0
    assert yi("workspace", "delete", wid, "--confirm") == {"applied": True}
    assert run("workspace", "show", wid)[0] != 0 and run("group", "show", gid)[0] != 0
    print("无窗口工作区、Git、脚本、供应商、设置、群成员审批和清理通过。", flush=True)


def check_headless_config(run, yi, history):
    new = ("session", "new", "scratch", "--agent", "antigravity")
    created = yi(*new, "--wait", "--model", "deep", "--effort", "high", "--speed", "priority")
    slug = created["session_id"]
    assert {slot["key"]: slot["current"] for slot in created["config"]} == {
        "test-provider": "deep", "thought_level": "high", "speed": "priority", "mode": "ask",
    }, created
    config = ("session", "config", slug)
    code, failure = run(*config, "--permission", "full-access", sender=slug)
    assert code != 0 and "由用户在应用或普通终端中执行" in failure["error"], failure
    updated = yi(*config, "--model", "fast", "--effort", "low", "--speed", "default")
    assert updated["accepted"] and updated["session_id"] == slug, updated
    assert run(*config, "--model", "nonexistent")[0] != 0
    assert yi("session", "show", slug)["config"] == updated["config"]
    sent = yi("session", "send", slug, "--text", "切换配置后发送")
    reply = yi("session", "wait", slug, sent["message_id"], "--timeout", "8")
    assert reply["state"] == "completed" and reply["replies"][-1].endswith("切换配置后发送"), reply
    assert yi("session", "show", slug)["unread"]
    assert yi("session", "mark-read", slug)["cleared"]
    assert not yi("session", "mark-read", slug)["cleared"]
    assert not next(row for row in yi("session", "list") if row["id"] == slug)["unread"]
    frame, = [entry for entry in history(slug) if "prompt_model" in entry]
    assert [frame[key] for key in ("prompt_model", "thought_level", "speed", "mode")] == [
        "fast", "low", "default", "ask",
    ], frame
    print("会话创建配置、运行时修改、权限限制及模拟 ACP 实际配置通过。", flush=True)


def check_busy_schedule(yi, fixture, history, prompts):
    bot = ("bot", "save", "--agent", "antigravity", "--name", "复用模型检查", "--text", "检查模型")
    bot_id = yi(*bot, "--model", "fast")["bot_id"]
    task = yi("schedule", "save", "--name", "复用忙碌会话", "--every", "60", "--bot", bot_id,
              "--reuse-session", "true", "--text", "合成流式回复")
    gate = fixture / "continue-stream"
    try:
        first = yi("schedule", "run", task["id"])["run_id"]
        run, = wait_for(lambda: yi("schedule", "show", task["id"])["runs"], "定时会话未创建")
        slug = run["session_id"]
        wait_for(lambda: prompts(slug) == ["合成流式回复"], "定时任务首轮未开始")
        yi(*bot, "--id", bot_id, "--model", "deep")
        second = yi("schedule", "run", task["id"])["run_id"]
        wait_for(lambda: yi("schedule", "show", task["id"])["run_count"] == 2, "复用任务未入队")
        assert yi("session", "wait", slug, second, "--timeout", "0")["state"] == "queued"
    finally:
        gate.touch()
    for message in (first, second):
        assert yi("session", "wait", slug, message, "--timeout", "8")["state"] == "completed"
    models = [frame["prompt_model"] for frame in history(slug) if "prompt_model" in frame]
    assert models == ["fast", "deep"], models
    print("复用忙碌的 Bot 会话时，下一轮使用更新后的默认模型。", flush=True)


def check_handoff(project, data, fixture, run, yi, history, prompts, open_app, close_app, cli, env):
    import win32gui
    import win32process

    root = data.parent

    def check_windows(engine):
        windows = []

        def inspect(hwnd, _):
            if win32process.GetWindowThreadProcessId(hwnd)[1] == engine.pid:
                name = win32gui.GetClassName(hwnd)
                if name in ("Zed::Window", "Zed::PlatformWindow"):
                    windows.append((name, win32gui.GetWindowText(hwnd)))

        # GPUI 的平台窗口和隐藏的工作台窗口也在顶层窗口列表中。
        win32gui.EnumWindows(inspect, None)
        assert not windows, ("yi serve 创建了 GPUI 窗口", engine.pid, windows)
        assert engine.poll() is None, ("yi serve 提前退出", engine.returncode)

    def reply(receipt, timeout="8"):
        return yi("session", "wait", receipt["session_id"], receipt["message_id"], "--timeout", timeout)

    def check_stream(receipt, previous_turns):
        slug = receipt["session_id"]
        with watch_session(cli, env, slug) as read:
            read("接管后恢复流式前段", lambda s: s["active_messages"] == [receipt["message_id"]]
                 and s["messages"] and s["messages"][-1]["text"] == "流式前段 · ")
        check_search(yi, slug, "流式前段", [("assistant", "流式前段 · ")] * (previous_turns + 1))

    def check_engine_session(engine):
        status = yi("status")
        assert status["background"] is True, status
        check_windows(engine)
        duplicate = subprocess.run([cli, "serve"], cwd=root, env=env, stdin=subprocess.DEVNULL,
                                   capture_output=True, encoding="utf-8", timeout=5,
                                   creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
        assert duplicate.returncode != 0 and "此数据目录已有" in duplicate.stderr, duplicate
        assert reply(in_flight, "0")["state"] == "running"
        check_stream(in_flight, 0)
        check_search(yi, original, "原回复", [("assistant", "原回复正在进行")])
        check_search(yi, original, "流式后段", [])
        queued = yi("session", "send", original, "--text", "接管后排队")
        assert reply(queued, "0")["state"] == "queued"
        (fixture / "continue-stream").touch()
        completed = reply(in_flight)
        assert completed["state"] == "completed" and completed["message_id"] == in_flight["message_id"], completed
        assert completed["replies"] == ["流式前段 · ", "流式后段 · 合成流式回复"], completed
        assert reply(cancelled, "0") == cancelled
        assert reply(queued)["replies"][-1] == "流式后段 · 接管后排队"
        check_search(yi, original, "流式后段", [
            ("assistant", "流式后段 · 合成流式回复"), ("assistant", "流式后段 · 接管后排队"),
        ])
        approval = yi("session", "send", original, "--text", "取消审批")
        assert reply(approval)["state"] == "awaiting_approval"
        details = yi("session", "show", original)
        assert details["pending_approvals"] == 1 and len(details["approvals"]) == 1, details
        to_resume = yi("session", "send", original, "--text", "手动恢复")
        yi("session", "cancel", original)
        assert reply(approval)["state"] == "cancelled"
        assert reply(to_resume, "0")["state"] == "queued"
        yi("session", "resume", original)
        assert reply(to_resume)["state"] == "completed"

        state = data / "library" / "workspace.json"
        previous = json.loads(state.read_text(encoding="utf-8"))
        assert run(*new, "--model", "denied", "--text", "配置失败禁止发送")[0] != 0
        assert json.loads(state.read_text(encoding="utf-8")) == previous
        assert run("session", "new", workspace, "--agent", "codex")[0] != 0
        created = yi(*new, "--model", "deep", "--wait", "--text", "无窗口首轮")
        assert created["config"][0]["current"] == "deep", created
        session = created["session_id"]
        assert created["workspace_id"] == workspace, created
        first = reply(created)
        assert first["state"] == "completed" and first["replies"][-1] == "流式后段 · 无窗口首轮", first
        sessions = yi("session", "list", "--workspace", workspace, "--since", "1h")
        provider = next(row["provider_session_id"] for row in sessions if row["id"] == session)
        sent = yi("session", "send", provider, "--text", "无窗口续聊")
        second = reply(sent)
        assert second["state"] == "completed" and second["replies"][-1] == "流式后段 · 无窗口续聊", second
        pending = yi("session", "send", session, "--text", "队列等待")
        wait_for(lambda: prompts(session)[-1:] == ["队列等待"], "模拟端未收到接管消息")
        assert reply(pending, "0")["state"] == "running"
        check_windows(engine)
        return pending, approval

    try:
        assert not (data / "workspace.lock").exists()
        with MCP_SMOKE.engine_host(cli, root, env, handoff=True) as engine:
            check_windows(engine)
            yi("project", "add", str(project))
            workspace = yi("workspace", "create", str(project), "--name", "审查")["id"]
            assert yi("workspace", "show", workspace)["name"] == "审查"
            new = ("session", "new", workspace, "--agent", "antigravity")
            cold = yi(*new, "--text", "冷启动")
            assert reply(cold)["state"] == "completed"
            source = cold["session_id"]
            with MCP_SMOKE.open_mcp(cli, root, env, workspace, source) as mcp:
                assert mcp.call("yi_status")["status"]["background"] is True
                assert mcp.call("yi_catalog") == yi("catalog")
                mcp.rejected("yi_session_send", id=source, text="自发自收", reason="另一个会话")
                created = mcp.call("yi_session_create", agent="antigravity", standalone=True,
                                   model="deep", text="MCP 首轮")
                target = created["session_id"]
                assert target in {row["id"] for row in mcp.items("yi_session_list", workspace=workspace)}
                assert reply(created)["replies"][-1] == "流式后段 · MCP 首轮"
                sent = mcp.call("yi_session_send", id=target, text="跨端续聊")
                result = mcp.call("yi_session_wait", id=target, message_id=sent["message_id"], timeout=8)
                assert result == reply(sent, "0"), result
                assert result["state"] == "completed" and source in result["replies"][-1], result
                assert result["replies"][-1].endswith("跨端续聊"), result
            failed = yi("session", "send", target, "--text", "模拟错误")
            failure = reply(failed)
            assert failure["state"] == "failed" and failure["error"] == yi("session", "show", target)["error"]
            lost = yi("session", "send", target, "--text", "模拟断开")
            assert reply(lost)["state"] == "failed"
            yi("session", "connect", target)
            resumed = yi("session", "send", target, "--text", "断线后重连")
            assert reply(resumed)["state"] == "completed"
            assert reply(lost, "0")["state"] == "failed"
            check_search(yi, target, "模拟断开", [("user", "模拟断开"), ("assistant", "历史回放 · 模拟断开")])
            check_search(yi, target, "断线后重连", [("user", "断线后重连"), ("assistant", "流式后段 · 断线后重连")])
            check_windows(engine)
            window = open_app()
        assert reply(cold, "0")["state"] == "completed"

        # 从订阅取得桌面输入框生成的消息 ID，在已有部分回复时取消，再直接发送下一轮。
        original = yi(*new, "--standalone", "--activate", "--wait")["session_id"]
        field = window.child_window(title="聊天消息", control_type="Edit")
        field.wait("exists enabled", timeout=8)
        field.set_edit_text("插话验收")
        wait_for(lambda: field.get_value() == "插话验收", "桌面输入框未更新")
        send = window.child_window(title="发送消息", control_type="Button")
        send.wait("exists enabled", timeout=8)
        send.invoke()
        with watch_session(cli, env, original) as read:
            partial = read("桌面首轮部分回复",
                           lambda s: s["messages"] and s["messages"][-1]["text"] == "原回复正在进行")
            first_id, = partial["active_messages"]
            yi("session", "cancel", original, "--message", first_id)
            cancelled = yi("session", "wait", original, first_id, "--timeout", "8")
            assert cancelled["state"] == "cancelled" and cancelled["message_id"] == first_id, cancelled
            assert cancelled["replies"] == ["原回复正在进行"], cancelled
            in_flight = yi("session", "send", original, "--text", "合成流式回复")
            assert in_flight["message_id"] != first_id, in_flight
            streaming = read("取消后续发", lambda s: s["messages"] and s["messages"][-1]["text"] == "流式前段 · ")
            assert streaming["active_messages"] == [in_flight["message_id"]], streaming
        close_app()
        with MCP_SMOKE.engine_host(cli, root, env, handoff=True) as engine:
            pending, approval = check_engine_session(engine)
            open_app()
        assert yi("status")["background"] is False
        assert reply(pending, "0")["state"] == "running"
        check_stream(pending, 2)
        check_search(yi, pending["session_id"], "无窗口首轮", [
            ("user", "无窗口首轮"), ("assistant", "流式后段 · 无窗口首轮"),
        ])
        check_search(yi, pending["session_id"], "队列等待", [("user", "队列等待")])
    finally:
        (fixture / "continue-stream").touch()
        (fixture / "continue-queue").touch()

    result = reply(pending)
    assert result["state"] == "completed" and result["message_id"] == pending["message_id"], result
    assert result["replies"] == ["流式前段 · ", "流式后段 · 队列等待"], result
    session = pending["session_id"]
    check_search(yi, session, "队列等待", [("user", "队列等待"), ("assistant", "流式后段 · 队列等待")])
    check_search(yi, session, "流式前段", [("assistant", "流式前段 · ")] * 3)
    assert prompts(session) == ["无窗口首轮", "无窗口续聊", "队列等待"]
    assert len({event["pid"] for event in history(session)}) == 1
    assert reply(cancelled, "0") == cancelled
    assert reply(in_flight, "0")["state"] == "completed"
    assert reply(approval, "0")["state"] == "cancelled"
    assert prompts(original) == ["插话验收", "合成流式回复", "接管后排队", "取消审批", "手动恢复"]
    assert len({event["pid"] for event in history(original)}) == 1
    print("无窗口宿主创建、续聊、取消、队列、配置回滚和双向交接通过，模拟 ACP 进程未重启。", flush=True)


def check_session_file(root, fixture, run, yi, history):
    workspace = next(item["id"] for item in yi("catalog")["workspaces"] if item["scratch"])
    new = ("session", "new", workspace, "--agent", "antigravity")
    path = root / "中文 提示.md"
    text = "  中文首行 🌏\r\n\r\n第二行\n末尾空白  \n"

    def prompts(session):
        return [event["request"]["params"]["prompt"][0]["text"] for event in history(session)
                if event.get("request", {}).get("method") == "session/prompt"]

    def read_reply(receipt, timeout="8"):
        return yi("session", "wait", receipt["session_id"], receipt["message_id"], "--timeout", timeout)

    path.write_bytes(text.encode("utf-8"))
    created = yi(*new, "--file", path.name, cwd=root)
    assert created["workspace_id"] == workspace and created["state"] == "queued", created
    session = created["session_id"]
    send = ("session", "send", session)
    reply = read_reply(created)
    assert reply["state"] == "completed" and reply["replies"][-1] == "流式后段 · " + text, reply
    assert prompts(session) == [text]
    path.write_bytes(text.encode("utf-8-sig"))
    created_with_bom = yi(*new, "--file", str(path), "--wait")
    assert created_with_bom["config"] and created_with_bom["state"] in ("queued", "submitted"), created_with_bom
    sent = yi(*send, "--file", str(path))
    for receipt in (created_with_bom, sent):
        reply = read_reply(receipt)
        assert reply["state"] == "completed" and reply["replies"][-1] == "流式后段 · " + text, reply
    assert prompts(created_with_bom["session_id"]) == [text]
    assert prompts(session) == [text, text]
    print("中文相对及绝对路径、UTF-8 签名、原始换行和首条消息回执通过。", flush=True)

    def session_ids():
        return {item["id"] for item in yi("session", "list", "--workspace", workspace, "--archived")}

    original_sessions = session_ids()
    for name, contents, error in (
        ("空文件", b"", "消息内容为空"),
        ("纯空白", " \t\r\n\u3000".encode("utf-8"), "消息内容为空"),
        ("仅签名", "".encode("utf-8-sig"), "消息内容为空"),
        ("签名和空白", " \t\r\n\u3000".encode("utf-8-sig"), "消息内容为空"),
        ("非 UTF-8", b"\xff\xfe", "无法读取 UTF-8 任务文件"),
        ("文件超限", b"a" * (1024 * 1024 + 1), "任务文件超过 1 MiB"),
        ("不存在", None, "无法访问任务文件"),
        ("目录", None, "任务文件必须是普通文件"),
    ):
        invalid = root / name
        if contents is not None:
            invalid.write_bytes(contents)
        elif name == "目录":
            invalid.mkdir()
        for command in (new, send):
            code, failure = run(*command, "--file", invalid.name, cwd=root)
            assert code != 0 and failure["ok"] is False and error in failure["error"], (name, failure)
    for command in (new, send):
        code, failure = run(*command, "--file", path.name, "--text", text, cwd=root)
        assert code == 2 and "--file" in failure["error"] and "--text" in failure["error"], failure
    assert session_ids() == original_sessions
    assert yi("session", "queue", session) == [] and prompts(session) == [text, text]
    print("空正文、非法 UTF-8、超限、缺失路径、目录和互斥参数均被拒绝，会话和队列无副作用。", flush=True)

    front = "流式前段 · "
    back = "流式后段 · "
    limit = 25_000
    fitting = limit - len(front)
    sample = ("中文🚀" * 40 + "\n\n") * 250
    for length, suffix in ((fitting - 1, ""), (fitting, ""), (fitting, "界"), (limit, ""), (limit, "🚀尾")):
        body = sample[:length - len(back) - 1] + "𠀀" + suffix
        path.write_bytes(body.encode("utf-8"))
        reply = read_reply(yi(*send, "--file", str(path)))
        expected = back + body
        assert reply["state"] == "completed", reply["state"]
        assert reply["replies"] == [front, expected[:fitting]], [len(part) for part in reply["replies"]]
        assert reply["truncated"] is (len(expected) > fitting), (length, suffix)
        last = yi("session", "read", session, "--limit", "1")[0]
        assert last["role"] == "assistant" and last["text"] == expected[:limit], (length, suffix, len(last["text"]))
        assert last["truncated"] is (len(expected) > limit), (length, suffix)
    print("session wait 累计 25,000 字符和 session read 单条 25,000 字符的多字节边界通过。", flush=True)

    path.write_bytes("队列等待".encode("utf-8"))
    held = yi(*send, "--file", str(path))
    wait_for(lambda: prompts(session)[-1] == "队列等待", "模拟端未收到等待消息")
    path.write_bytes(text.encode("utf-8"))
    queued = yi(*send, "--file", str(path))
    for receipt, expected in ((held, "running"), (queued, "queued")):
        current = read_reply(receipt, "0")
        assert current["state"] == expected and "timed_out" not in current, current
        start = time.monotonic()
        expired = read_reply(receipt, "1")
        elapsed = time.monotonic() - start
        assert expired["state"] == expected and expired["timed_out"] and elapsed >= 0.9, (expired, elapsed)
        assert expired["message_id"] == receipt["message_id"], expired
    unknown = "00000000-0000-0000-0000-000000000000"
    code, failure = run("session", "wait", session, unknown, "--timeout", "1")
    assert code != 0 and "找不到消息" in failure["error"], failure
    (fixture / "continue-queue").touch()
    for receipt, expected in ((held, "队列等待"), (queued, text)):
        reply = read_reply(receipt)
        assert reply["state"] == "completed" and "timed_out" not in reply, reply
        assert reply["replies"][-1] == back + expected, reply
    print("运行中和排队查询、限时等待、无效消息 ID、超时后按原 ID 取回各自回复均通过。", flush=True)


def check_helper_archive(data, fixture, workspace, source, bot, yi, run, prompts, restart_app):
    new = ("session", "new", workspace, "--agent", "antigravity")

    def show(session):
        return yi("session", "show", session)

    def reply(receipt, state="completed"):
        result = yi("session", "wait", receipt["session_id"], receipt["message_id"], "--timeout", "8", sender=source)
        assert result["state"] == state, result
        return result

    def archived(session):
        wait_for(lambda: show(session)["status"] == "archived", f"协助会话未归档 {session}")
        assert show(session)["helper_for"] == source
        assert session not in {item["id"] for item in yi("session", "list")}
        rows = yi("session", "list", "--archived", "--parent", source, "--side-chat", "--workspace", workspace)
        assert session in {item["id"] for item in rows}
        assert all(item["helper_for"] == source and item["side_chat"] for item in rows), rows

    def check_state(session, queued=0, approvals=0, questions=0):
        expected = dict(queue_count=queued, pending_approvals=approvals, pending_questions=questions, has_draft=False)
        listed = next(row for row in yi("session", "list", "--parent", source, "--archived") if row["id"] == session)
        for row in (listed, show(session)):
            assert {key: row[key] for key in expected} == expected, row

    def skipped(session, reason):
        result = yi("session", "archive", session)
        assert result["archived"] == [] and len(result["skipped"]) == 1, result
        item = result["skipped"][0]
        assert item["id"] == session and reason in item["reason"], item

    assert run(*new, "--text", "无效来源", sender="missing-session")[0] != 0
    gate = fixture / "continue-queue"
    gate.unlink(missing_ok=True)
    final_gate = fixture / "continue-compact"
    first = yi(*new, "--text", "队列等待", sender=source)
    assert first["helper_for"] == source and first["side_chat"], first
    helper = first["session_id"]
    try:
        wait_for(lambda: prompts(helper) == ["队列等待"], "协助任务未启动")
        second = yi("session", "send", helper, "--text", "协助第二轮", sender=source)
        assert show(helper)["status"] == "running" and second["state"] == "queued"
        check_state(helper, queued=1)
        skipped(helper, "运行中")
        assert not yi("session", "list", "--parent", source[:-1], "--archived")
        third = yi("session", "send", helper, "--text", "紧凑模式验收")
        restart_app(gate.touch)
        wait_for(lambda: len(prompts(helper)) == 3, "未执行最后一条待发消息")
        assert show(helper)["status"] == "running"
        restart_app(final_gate.touch)
    finally:
        gate.touch()
        final_gate.touch()
    archived(helper)
    check_state(helper)
    assert "队列等待" in reply(first)["replies"][-1]
    assert "协助第二轮" in reply(second)["replies"][-1]
    assert "紧凑模式验收" in reply(third)["replies"][-1]
    assert yi("status")["session_id"] == source
    assert len(prompts(helper)) == 3
    last = yi("session", "read", helper, "--limit", "1", sender=source)
    assert len(last) == 1 and "紧凑模式验收" in last[0]["text"]
    assert run("session", "wait", helper, "00000000-0000-0000-0000-000000000000", "--timeout", "0")[0] != 0
    configured = yi(*new, "--model", "fast", "--text", "带配置的协助", sender=source)
    assert configured["helper_for"] == source and configured["side_chat"], configured
    assert "带配置的协助" in reply(configured)["replies"][-1]
    archived(configured["session_id"])
    launched = yi("bot", "run", workspace, bot, sender=source)
    assert launched["helper_for"] == source and launched["side_chat"], launched
    archived(launched["session_id"])
    assert "Bot 验收" in reply(launched)["replies"][-1]
    restart_app()
    assert "协助第二轮" in reply(second)["replies"][-1]
    assert yi("session", "read", helper, "--limit", "1") == last
    results = data / "library" / "helper-results"
    yi("session", "delete", launched["session_id"], "--confirm")
    assert not (results / (launched["session_id"] + ".json")).exists()
    yi("session", "restore", helper)
    assert show(helper)["helper_for"] is None and not (results / (helper + ".json")).exists()
    yi("session", "open", source)
    reply(yi("session", "send", helper, "--text", "恢复后普通对话"))
    assert show(helper)["status"] != "archived"
    print("协助会话关窗接回、队列完成、自动归档、配置、Bot、重启读取回执和恢复通过。", flush=True)

    failed = yi(*new, "--text", "模拟错误", sender=source)
    reply(failed, "failed")
    assert show(failed["session_id"])["status"] == "failed"
    approval = yi(*new, "--text", "取消审批", sender=source)
    reply(approval, "awaiting_approval")
    check_state(approval["session_id"], approvals=1)
    skipped(approval["session_id"], "待审批")
    yi("session", "cancel", approval["session_id"])
    reply(approval, "cancelled")
    assert show(approval["session_id"])["status"] != "archived"
    question = yi(*new, "--text", "取消表单", sender=source)
    reply(question, "awaiting_answer")
    check_state(question["session_id"], questions=1)
    skipped(question["session_id"], "待回答")
    yi("session", "cancel", question["session_id"])
    reply(question, "cancelled")
    visible = yi(*new, "--activate", "--text", "前台会话", sender=source)
    assert visible["helper_for"] is None and visible["side_chat"], visible
    reply(visible)
    assert show(visible["session_id"])["helper_for"] is None
    empty = yi(*new, "--wait", sender=source)["session_id"]
    assert show(empty)["status"] == "ready"
    yi("session", "open", empty)
    reply(yi("session", "send", empty, "--text", "正在查看的协助", sender=source))
    assert yi("status")["session_id"] == source and show(empty)["status"] == "ready"
    yi("session", "open", visible["session_id"])
    archived(empty)
    assert show(visible["session_id"])["status"] != "archived"
    print("失败、审批、取消、显式前台会话保留和正在查看时延后归档通过。", flush=True)

    retry = yi(*new, "--wait", sender=source)
    assert retry["helper_for"] == source and retry["side_chat"], retry
    retry_id = retry["session_id"]
    blocker = results / (retry_id + ".json")
    blocker.mkdir()
    try:
        receipt = yi("session", "send", retry_id, "--text", "保存失败后自动重试")
        saved_reply = reply(receipt)
        time.sleep(0.25)
        assert show(retry_id)["status"] != "archived"
        assert reply(receipt) == saved_reply
    finally:
        blocker.rmdir()
    archived(retry_id)
    assert reply(receipt) == saved_reply
    print("协助结果写盘失败时保留回执，移除故障后自动重试通过。", flush=True)

    resumed = yi(*new, "--wait", sender=source)["session_id"]
    blocker = results / (resumed + ".json")
    blocker.mkdir()
    try:
        before = yi("session", "send", resumed, "--text", "归档前的第一轮")
        reply(before)
        time.sleep(0.25)
    finally:
        blocker.rmdir()
    during = yi("session", "send", resumed, "--text", "取消等待回复")
    wait_for(lambda: show(resumed)["status"] == "running", "重试前的下一轮未启动")
    time.sleep(2.2)
    assert show(resumed)["status"] == "running"
    yi("session", "cancel", resumed)
    reply(during, "cancelled")
    assert show(resumed)["status"] != "archived"
    after = yi("session", "send", resumed, "--text", "取消后再次成功")
    reply(after)
    archived(resumed)
    reply(before)
    reply(during, "cancelled")
    print("自动归档重试期间新轮次运行、取消、再次完成和历史回执通过。", flush=True)

    manual = yi(*new, "--wait", sender=source)["session_id"]
    yi("session", "open", manual)
    sent = yi("session", "send", manual, "--text", "手动归档并重启")
    expected_reply = reply(sent)
    messages = yi("session", "read", manual)
    normal = yi(*new, "--wait")
    assert normal["helper_for"] is None and normal["side_chat"], normal
    normal_id = normal["session_id"]
    alias = show(manual)["provider_session_id"]
    batch = yi("session", "archive", alias, normal_id, manual, empty, "missing-session")
    assert batch["archived"] == [manual, normal_id], batch
    assert [item["id"] for item in batch["skipped"]] == [manual, empty, "missing-session"], batch
    assert all(word in item["reason"] for word, item in zip(("重复", "已归档", "找不到"), batch["skipped"])), batch
    archived(manual)
    assert show(normal_id)["status"] == "archived" and run("session", "read", normal_id)[0] != 0
    assert yi("session", "read", manual) == messages and reply(sent) == expected_reply
    assert yi("session", "archive", failed["session_id"]) == {"archived": [failed["session_id"]], "skipped": []}
    restart_app()
    archived(manual)
    assert yi("session", "read", manual) == messages and reply(sent) == expected_reply
    reply(failed, "failed")
    yi("session", "restore", manual)
    assert show(manual)["helper_for"] is None and not (results / (manual + ".json")).exists()
    print("手动归档、混合批量跳过、失败结果、重启读取及恢复清理通过。", flush=True)


def notification_events(prompts, session):
    return [json.loads(text.splitlines()[-1]) for text in prompts(session)
            if text.startswith("[yi-code 异步协作结果]")]


def start_mixed_batch(yi, prompts, source, batch):
    bot = yi("bot", "save", "--name", "复核员", "--agent", "antigravity", "--text", "队列等待",
             "--model", "deep", "--effort", "high", "--fast")["bot_id"]
    helper = yi("session", "new", "scratch", "--agent", "antigravity", "--text", "检查接口",
                "--batch", batch, sender=source)
    result = yi("session", "wait", helper["session_id"], helper["message_id"], "--timeout", "8")
    assert result["state"] == "completed", result
    wait_for(lambda: not yi("status")["busy"], "普通助手完成后宿主仍忙碌")
    bot_job = yi("bot", "run", "scratch", bot, "--batch", batch, sender=source)
    wait_for(lambda: prompts(bot_job["session_id"]) == ["队列等待"], "批次 Bot 未收到任务")
    assert helper["helper_for"] == bot_job["helper_for"] == source
    return helper, bot_job


def check_archived_helper(yi, source, job, text):
    slug = job["session_id"]

    def archived():
        session = yi("session", "show", slug)
        return session if session["status"] == "archived" else None

    saved = wait_for(archived, f"助手未归档 {slug}")
    assert saved["helper_for"] == source and saved["side_chat"], saved
    result = yi("session", "wait", slug, job["message_id"], "--timeout", "8")
    assert result["state"] == "completed" and result["replies"][-1] == "流式后段 · " + text, result
    last, = yi("session", "read", slug, "--limit", "1", sender=source)
    assert last["role"] == "assistant" and last["text"].endswith(text), last


def check_notifications(data, fixture, run, yi, prompts, restart_app=None):
    new = ("session", "new", "scratch", "--agent", "antigravity")
    source = yi(*new, "--wait", "--name", "异步发起人")["session_id"]
    target = yi(*new, "--wait", "--name", "独立目标")["session_id"]

    def show(session):
        return yi("session", "show", session)

    def events(session=source):
        return notification_events(prompts, session)

    def verify(receipt, state="completed", owner=source):
        assert receipt["notify_registered"], receipt
        event_id = receipt["notification_id"]
        event = wait_for(lambda: next((e for e in events(owner) if e["event_id"] == event_id), None),
                         f"发起人未收到回传 {event_id}")
        assert event["source_session_id"] == owner and event["event"] == "yi.session.result", event
        item, = [item for item in event["tasks"] if item["message_id"] == receipt["message_id"]]
        assert item["session_id"] == receipt["session_id"] and item["state"] == state, item
        assert sum(e["event_id"] == event_id for e in events(owner)) == 1
        wait_for(lambda: show(owner)["status"] in ("ready", "unread"), "发起会话未结束汇总")
        return event

    def wait(receipt, state="completed"):
        result = yi("session", "wait", receipt["session_id"], receipt["message_id"], "--timeout", "8")
        assert result["state"] == state, result
        return result

    assert run(*new, "--notify", "--text", "缺少来源")[0] != 0
    assert run(*new, "--notify", sender=source)[0] != 0
    plain = yi("session", "send", target, "--text", "普通任务", sender=source)
    assert not plain["notify_registered"]
    wait(plain)
    assert not events()
    first = yi("session", "send", target, "--text", "第一项任务", "--notify", sender=source)
    assert "第一项任务" in verify(first)["tasks"][0]["summary"]
    configured = yi(*new, "--model", "deep", "--text", "带配置的后台任务", "--notify", sender=source)
    assert verify(configured)["tasks"][0]["model"] == "模拟深度"
    wait_for(lambda: show(configured["session_id"])["status"] == "archived", "协助会话未自动归档")
    wait(configured)
    print("异步回传来源、已有会话、带配置创建、自动唤醒和归档回执通过。", flush=True)

    if restart_app is None:
        batch = "无窗口混合协作"
        gate = fixture / "continue-queue"
        try:
            helper, bot_job = start_mixed_batch(yi, prompts, source, batch)
            assert run("session", "batch-close", batch, sender=target)[0] != 0
            closed = yi("session", "batch-close", batch, sender=source)
            assert closed["closed"] and closed["task_count"] == 2, closed
            assert closed["notification_id"] == helper["notification_id"] == bot_job["notification_id"]
            assert run("session", "batch-close", batch, sender=source)[0] != 0
            assert not any(event["event_id"] == closed["notification_id"] for event in events())
        finally:
            gate.touch()
        summary = verify(helper)
        assert summary == verify(bot_job) and summary["batch"] == batch, summary
        assert [task["message_id"] for task in summary["tasks"]] == [helper["message_id"], bot_job["message_id"]]
        for job, text in ((helper, "检查接口"), (bot_job, "队列等待")):
            check_archived_helper(yi, source, job, text)

        # Headless 同样验收：支持 Steer 的会话运行中自动插话注入、拒绝后单次回退以及无插话智能体排队唤醒。
        hold_steered = fixture / "hold-steered-turn"
        hold_steered.touch()
        try:
            live_turn = yi("session", "send", source, "--text", "插话验收")
            wait_for(lambda: prompts(source)[-1] == "插话验收", "无窗口未开始可插话轮次")
            user = yi("session", "send", source, "--text", "无窗口继续提问")
            auto_steered = yi(*new, "--text", "无窗口实时回传", "--notify", sender=source)
            wait_for(
                lambda: any(e["event_id"] == auto_steered["notification_id"] for e in events()),
                "无窗口异步结果未自动插话注入",
            )
            assert [q["id"] for q in yi("session", "queue", source)] == [user["message_id"]]
            finisher = yi("session", "send", source, "--text", "插话后完成")
            yi("session", "steer", source, finisher["message_id"])
        finally:
            hold_steered.unlink(missing_ok=True)
        wait(live_turn)
        wait(user)

        reject_steer = fixture / "reject-notification-steer"
        reject_steer.touch()
        try:
            reject_turn = yi("session", "send", source, "--text", "插话验收")
            wait_for(lambda: prompts(source)[-1] == "插话验收", "无窗口未开始拒绝插话轮次")
            fallback_job = yi(*new, "--text", "无窗口插话被拒", "--notify", sender=source)
            wait_for(
                lambda: [q["id"] for q in yi("session", "queue", source)] == [fallback_job["notification_id"]],
                "无窗口插话被拒后未回退队列",
            )
            assert yi("session", "wait", source, fallback_job["notification_id"], "--timeout", "0")["state"] == "queued"
            finisher = yi("session", "send", source, "--text", "插话后完成")
            yi("session", "steer", source, finisher["message_id"])
        finally:
            reject_steer.unlink(missing_ok=True)
        wait(reject_turn)
        wait_for(
            lambda: yi("session", "wait", source, fallback_job["notification_id"], "--timeout", "0")["state"]
            == "completed",
            "无窗口插话回退后未完成常规汇总",
        )
        wait_for(lambda: show(source)["status"] in ("ready", "unread"), "无窗口回退汇总后未空闲")

        no_steer_gate = fixture / "no-steering-support"
        no_steer_gate.touch()
        try:
            downgraded = yi(*new, "--wait", "--name", "无窗口降级无插话")["session_id"]
            busy = yi("session", "send", downgraded, "--text", "插话验收")
            wait_for(
                lambda: prompts(downgraded) and prompts(downgraded)[-1] == "插话验收",
                "无窗口降级会话未开始",
            )
            first_q = yi(*new, "--text", "触发能力降级", "--notify", sender=downgraded)
            wait_for(lambda: show(downgraded)["queue_count"] == 1, "能力降级后首条通知未回退队列")
            second_q = yi(*new, "--text", "降级后直接排队", "--notify", sender=downgraded)
            wait_for(lambda: show(downgraded)["queue_count"] == 2, "能力降级后第二条通知未直接排队")
            assert run("session", "steer", downgraded, second_q["notification_id"])[0] != 0
            yi("session", "cancel", downgraded)
        finally:
            no_steer_gate.unlink(missing_ok=True)
        wait_for(
            lambda: yi("session", "wait", downgraded, first_q["notification_id"], "--timeout", "0")["state"]
            == "completed",
            "能力降级后首条回退通知未完成汇总",
        )
        assert sum(e["event_id"] == first_q["notification_id"] for e in events(downgraded)) == 2
        verify(second_q, owner=downgraded)
        print("普通助手先完成、Bot 收批后完成、无窗口自动插话与降级回退及归档 wait/read 通过。", flush=True)
        return

    hold = fixture / "hold-notification"
    hold.touch()
    try:
        failed = yi(*new, "--text", "模拟错误", "--notify", sender=source)
        wait_for(lambda: any(e["event_id"] == failed["notification_id"] for e in events()), "失败未唤醒")
        code, body = run("session", "send", target, "--text", "循环回传", "--notify", sender=source)
        assert code and "汇总轮次" in body["error"], body
        code, body = run(*new, "--text", "汇总时新建会话", sender=source)
        assert code and "汇总轮次" in body["error"], body
        restart_app()
        assert run(*new, "--text", "重启后循环回传", "--notify", sender=source)[0] != 0
    finally:
        hold.unlink(missing_ok=True)
    assert "-32603" in verify(failed, "failed")["tasks"][0]["summary"]
    cancelled = yi(*new, "--text", "取消审批", "--notify", sender=source)
    wait(cancelled, "awaiting_approval")
    assert not any(e["event_id"] == cancelled["notification_id"] for e in events())
    yi("session", "cancel", cancelled["session_id"])
    verify(cancelled, "cancelled")
    print("失败、取消、审批边界及汇总轮次重启防循环通过。", flush=True)

    # 1) 支持 Steer 的智能体（Antigravity）：同轮派发的协作结果越过普通排队消息自动插话注入当前轮；拒绝时仅尝试一次并无损回退队列。
    hold_steered = fixture / "hold-steered-turn"
    hold_steered.touch()
    try:
        live_turn = yi("session", "send", source, "--text", "插话验收")
        wait_for(lambda: prompts(source)[-1] == "插话验收", "未开始可插话轮次")
        user = yi("session", "send", source, "--text", "用户继续提问")
        auto_steered = yi(*new, "--text", "运行中实时回传", "--notify", sender=source)
        wait_for(
            lambda: any(e["event_id"] == auto_steered["notification_id"] for e in events()),
            "同轮异步结果未在运行中自动插话注入",
        )
        queue = yi("session", "queue", source)
        assert [q["id"] for q in queue] == [user["message_id"]], queue
        in_turn = yi("session", "wait", source, auto_steered["notification_id"], "--timeout", "0")
        assert in_turn["state"] == "running" and in_turn["steered"] is True, in_turn
        finisher = yi("session", "send", source, "--text", "插话后完成")
        yi("session", "steer", source, finisher["message_id"])
    finally:
        hold_steered.unlink(missing_ok=True)
    wait(live_turn)
    steered_done = yi("session", "wait", source, auto_steered["notification_id"], "--timeout", "8")
    assert steered_done["state"] == "completed" and steered_done["steered"] is True, steered_done
    assert "已汇总协作结果" in "".join(steered_done["replies"]), steered_done
    wait(user)
    assert prompts(source)[-1] == "用户继续提问", prompts(source)

    reject_steer = fixture / "reject-notification-steer"
    reject_steer.touch()
    try:
        reject_turn = yi("session", "send", source, "--text", "插话验收")
        wait_for(lambda: prompts(source)[-1] == "插话验收", "未开始拒绝插话轮次")
        fallback_job = yi(*new, "--text", "插话被拒回退", "--notify", sender=source)
        wait_for(
            lambda: [q["id"] for q in yi("session", "queue", source)] == [fallback_job["notification_id"]],
            "插话被拒后通知未回退队列",
        )
        queued_back = yi("session", "wait", source, fallback_job["notification_id"], "--timeout", "0")
        assert queued_back["state"] == "queued", queued_back
        rejected_attempts = sum(e["event_id"] == fallback_job["notification_id"] for e in events())
        assert rejected_attempts == 1, rejected_attempts
        finisher = yi("session", "send", source, "--text", "插话后完成")
        yi("session", "steer", source, finisher["message_id"])
    finally:
        reject_steer.unlink(missing_ok=True)
    wait(reject_turn)
    wait_for(
        lambda: yi("session", "wait", source, fallback_job["notification_id"], "--timeout", "0")["state"]
        == "completed",
        "插话被拒回退后未在空闲时完成常规汇总",
    )
    wait_for(lambda: show(source)["status"] in ("ready", "unread"), "回退汇总后未恢复空闲")
    assert sum(e["event_id"] == fallback_job["notification_id"] for e in events()) == 2

    # 2) 不支持 Steer 的智能体（OpenCode 未声明 steering 扩展）：通知与用户消息依序排队，轮末自动唤醒。
    yi("provider", "enable", "opencode")
    gate = fixture / "continue-queue"
    gate.unlink(missing_ok=True)
    try:
        no_steer = yi("session", "new", "scratch", "--agent", "opencode", "--wait", "--name", "无插话发起人")[
            "session_id"
        ]
        try:
            busy = yi("session", "send", no_steer, "--text", "队列等待")
            wait_for(
                lambda: prompts(no_steer) and prompts(no_steer)[-1] == "队列等待",
                "无插话会话未开始忙碌轮次",
            )
            user = yi("session", "send", no_steer, "--text", "用户继续提问")
            queued = yi(*new, "--text", "异步完成", "--notify", sender=no_steer)
            wait_for(lambda: show(no_steer)["queue_count"] == 2, "无插话会话用户消息与通知没有依序排队")
            queue = yi("session", "queue", no_steer)
            assert [q["id"] for q in queue] == [user["message_id"], queued["notification_id"]], queue
            assert queue[1]["notification"] and not queue[0].get("notification")
            assert run("session", "steer", no_steer, queued["notification_id"])[0] != 0
            restart_app(enabled=("antigravity", "opencode"))
            assert show(no_steer)["queue_count"] == 2 and not show(no_steer)["can_steer"]
        finally:
            gate.touch()
        verify(queued, owner=no_steer)
        assert prompts(no_steer)[-2] == "用户继续提问"
        wait(busy)
        yi("session", "archive", no_steer)
    finally:
        yi("provider", "disable", "opencode")
    print("自动插话注入、拒绝单次回退、无插话智能体排队及重启接回通过。", flush=True)

    gate.unlink(missing_ok=True)
    try:
        detached = yi(*new, "--text", "队列等待", "--notify", sender=source)
        worker = detached["session_id"]
        wait_for(lambda: prompts(worker) == ["队列等待"], "后台任务未启动")

        def finish_without_window():
            gate.touch()
            trace = fixture / f"{worker}.jsonl"
            wait_for(lambda: any(json.loads(line).get("finished") == "队列等待"
                                 for line in trace.read_text(encoding="utf-8").splitlines()), "关窗后任务未完成")
            assert not any(e["event_id"] == detached["notification_id"] for e in events())

        restart_app(finish_without_window)
    finally:
        gate.touch()
    verify(detached)
    assert prompts(worker) == ["队列等待"]
    print("关窗期间无轮询完成任务、重启后自动唤醒且不重发任务通过。", flush=True)

    for text, state in (("取消审批", "awaiting_approval"), ("取消表单", "awaiting_answer")):
        pending = yi("session", "send", source, "--text", text)
        wait(pending, state)
        event = yi(*new, "--text", "等待人工处理", "--notify", sender=source)
        wait_for(lambda: show(source)["queue_count"] == 1, "审批或追问时未排队")
        assert show(source)["status"] == state and prompts(source)[-1] == text
        yi("session", "cancel", source)
        verify(event)

    yi("session", "close", source)
    closed = yi(*new, "--text", "关闭标签期间完成", "--notify", sender=source)
    wait_for(lambda: show(source)["queue_count"] == 1, "关闭期间未保留通知")
    restart_app()
    assert show(source)["closed"] and show(source)["queue_count"] == 1
    yi("session", "open", source)
    verify(closed)
    print("审批与追问期间排队、关闭后重启再开启投递通过。", flush=True)

    gate.unlink(missing_ok=True)
    try:
        archived = yi(*new, "--text", "队列等待", "--notify", sender=source)
        wait_for(lambda: prompts(archived["session_id"]) == ["队列等待"], "归档测试未启动")
        assert yi("session", "archive", source)["archived"] == [source]
        restart_app()
    finally:
        gate.touch()
    wait_for(lambda: show(source)["queue_count"] == 1, "归档通知未持久化")
    restart_app()
    assert show(source)["status"] == "archived" and show(source)["queue_count"] == 1
    yi("session", "restore", source)
    verify(archived)
    deleted = yi(*new, "--wait")["session_id"]
    doomed = yi(*new, "--text", "取消等待回复", "--notify", sender=deleted)
    wait_for(lambda: show(doomed["session_id"])["status"] == "running", "删除测试未启动")
    yi("session", "delete", deleted, "--confirm")
    yi("session", "cancel", doomed["session_id"])
    wait(doomed, "cancelled")
    assert not events(deleted) and deleted not in (data / "library" / "queued-messages.json").read_text(encoding="utf-8")
    print("归档跨重启休眠、恢复时回传、删除发起人终止回调通过。", flush=True)

    batch = "分项验收"
    quick = yi(*new, "--text", "先完成", "--batch", batch, sender=source)
    wait(quick)
    restart_app()
    assert not any(e["batch"] == batch for e in events())
    slow = yi(*new, "--text", "取消等待回复", "--batch", batch, sender=source)
    bad = yi(*new, "--text", "模拟错误", "--notify", "--batch", batch, sender=source)
    wait(bad, "failed")
    wait_for(lambda: show(slow["session_id"])["status"] == "running", "批次慢任务未启动")
    assert run("session", "batch-close", batch, sender=target)[0] != 0
    receipt = yi("session", "batch-close", batch, sender=source)
    assert receipt["task_count"] == 3 and receipt["notification_id"] == quick["notification_id"]
    assert run("session", "batch-close", batch, sender=source)[0] != 0
    reused = yi("session", "send", target, "--text", "第二组", "--batch", batch, sender=source)
    assert reused["notification_id"] != quick["notification_id"]
    assert yi("session", "batch-close", batch, sender=source)["task_count"] == 1
    verify(reused)
    restart_app()
    assert not any(e["event_id"] == quick["notification_id"] for e in events())
    yi("session", "cancel", slow["session_id"])
    summary = verify(quick)
    assert summary == verify(bad, "failed") == verify(slow, "cancelled")
    assert [item["state"] for item in summary["tasks"]] == ["completed", "cancelled", "failed"], summary
    restart_app()
    assert len([e for e in events() if e["batch"] == batch]) == 2
    # 日志包含每一次 ACP 请求。只有模拟拒绝的通知会先尝试插话，再从队列投递。
    attempts = Counter(event["event_id"] for event in events())
    assert attempts.pop(fallback_job["notification_id"]) == 2
    assert all(count == 1 for count in attempts.values()), attempts
    print("收批前快速完成、同名并发复用、跨重启、每批仅一次混合结果汇总通过。", flush=True)

    before_rollback = len(events())
    assert run(*new, "--name", "", "--text", "创建应失败", "--notify", sender=source)[0] != 0
    assert run(*new, "--model", "denied", "--text", "配置应失败", "--batch", "错误配置", sender=source)[0] != 0
    assert run("session", "batch-close", "错误配置", sender=source)[0] != 0
    gate.unlink(missing_ok=True)
    try:
        holding = yi("session", "send", target, "--text", "队列等待")
        wait_for(lambda: prompts(target)[-1] == "队列等待", "独立目标未进入忙碌状态")
        pending = yi("session", "send", target, "--text", "排队再处理", "--notify", sender=source)
        dropped = yi("session", "send", target, "--text", "移出待发队列", "--notify", sender=source)
        assert pending["state"] == dropped["state"] == "queued"
        yi("session", "dequeue", target, dropped["message_id"])
        verify(dropped, "cancelled")
        restart_app()
    finally:
        gate.touch()
    verify(pending)
    wait(holding)
    assert len(events()) == before_rollback + 2, events()[before_rollback:]
    print("创建与配置失败回滚、独立目标排队、移出队列和重启后完成通过。", flush=True)

    def concurrent(index):
        return yi(*new, "--text", f"并发任务 {index}", "--batch", "同时派发", sender=source)

    with ThreadPoolExecutor(max_workers=4) as pool:
        jobs = list(pool.map(concurrent, range(4)))
    closed = yi("session", "batch-close", "同时派发", sender=source)
    assert closed["task_count"] == 4
    summary = verify(jobs[0])
    assert {j["message_id"] for j in jobs} == {task["message_id"] for task in summary["tasks"]}
    assert len([e for e in events() if e["batch"] == "同时派发"]) == 1
    print("四会话并发派发、一次收批汇总通过。", flush=True)

    disconnected = yi(*new, "--notify", "--text", "模拟断开", sender=source)
    verify(disconnected, "failed")
    wait(disconnected, "failed")
    auth = fixture / "auth-required"
    auth.touch()
    try:
        unavailable = yi(*new, "--notify", "--text", "连接失败", sender=source)
        verify(unavailable, "failed")
        wait(unavailable, "failed")
        assert show(unavailable["session_id"])["queue_count"] == 0
    finally:
        auth.unlink(missing_ok=True)
    print("执行中断线和连接失败的终态回传通过。", flush=True)

    bot = yi("bot", "save", "--name", "协作助手", "--agent", "antigravity", "--text", "核对结果")["bot_id"]
    child = yi(*new, "--wait", sender=source)
    assert child["helper_for"] == source and not child["allow_delegation"]
    for args in (new, (*new, "--activate"), (*new, "--allow-delegation"), ("bot", "run", "scratch", bot)):
        code, body = run(*args, sender=child["session_id"])
        assert code and "未获准" in body["error"], body
    assert not yi("session", "list", "--parent", child["session_id"], "--archived")
    leader = yi(*new, "--wait", "--allow-delegation", sender=source)["session_id"]
    restart_app()
    assert show(leader)["allow_delegation"]
    sub = yi(*new, "--text", "检查接口", "--batch", "嵌套", sender=leader)
    bot_job = yi("bot", "run", "scratch", bot, "--batch", "嵌套", sender=leader)
    assert sub["helper_for"] == bot_job["helper_for"] == leader
    assert sub["notification_id"] == bot_job["notification_id"] and not sub["allow_delegation"]
    assert yi("session", "batch-close", "嵌套", sender=leader)["task_count"] == 2
    wait_for(lambda: len(events(leader)) == 1, "已授权的协作分派未汇总")
    assert [t["message_id"] for t in events(leader)[0]["tasks"]] == [sub["message_id"], bot_job["message_id"]]
    wait_for(lambda: show(leader)["status"] == "archived", "汇总完成后协作会话未归档")
    print("默认禁止协作会话继续创建、显式授权跨重启保留、Bot 与会话统一汇总通过。", flush=True)


def check_memory_bot(root, data, run, yi, history, restart_app):
    from pywinauto import Application

    def memory(target="global", sender=None):
        return yi("memory", "list", "--target", target, sender=sender)

    def add(target, text, sender=None):
        return yi("memory", "add", "--target", target, "--text", text, sender=sender)["entry"]

    def contents(target="global", sender=None):
        return [item["content"] for item in memory(target, sender)["entries"]]

    def memory_history(target="global"):
        path = Path(memory(target)["file"]).with_name("history.jsonl")
        return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]

    global_note = "全局样本一号"
    original_note = "全局原始样本"
    assert contents() == []
    assert add("global", f"  {original_note}  ")["content"] == original_note
    assert add("global", original_note)["index"] == 1
    assert yi("memory", "update", "--target", "global", "--index", "1", "--text", global_note)["entry"]["content"] == global_note
    assert yi("memory", "delete", "--target", "global", "--index", "1")["removed"]["content"] == global_note
    assert run("memory", "delete", "--target", "global", "--index", "1")[0] != 0
    assert contents() == []
    assert [(entry["action"], entry.get("before"), entry.get("after")) for entry in memory_history()] == [
        ("add", None, original_note), ("update", original_note, global_note), ("delete", global_note, None),
    ]
    add("global", global_note)
    print("记忆增删改、去重、无效序号和变更历史通过。", flush=True)

    project_a_note, project_b_note = "甲项目专属样本", "乙项目专属样本"
    bot_a_note, bot_b_note = "甲 Bot 专属样本", "乙 Bot 专属样本"
    persona_a, persona_b = "甲角色绝密验收标记", "乙角色绝密验收标记"
    workspaces = []
    for name in ("甲 项目", "乙 项目"):
        directory = root / name
        directory.mkdir()
        yi("project", "add", str(directory))
        workspaces.append(yi("workspace", "create", str(directory), "--name", name)["id"])
    workspace_a, workspace_b = workspaces
    source_a = yi("session", "new", workspace_a, "--agent", "antigravity", "--name", "甲会话")["session_id"]
    source_b = yi("session", "new", workspace_b, "--agent", "antigravity", "--name", "乙会话",
                  "--standalone", "--activate")["session_id"]
    assert yi("status")["session_id"] == source_b
    target_a = yi("memory", "targets", sender=source_a)["current_project"]["project_target"]
    target_b = yi("memory", "targets", sender=source_b)["current_project"]["project_target"]
    assert target_a != target_b
    wait_for(lambda: yi("session", "show", source_b)["status"] == "ready", "乙会话未连接")
    connected_id = yi("session", "show", source_b)["provider_session_id"]
    assert connected_id
    add("project", project_a_note, sender=source_a)
    add(target_b, project_b_note)
    assert contents("project", source_a) == contents(target_a) == [project_a_note]
    assert contents("project", source_b) == contents(target_b) == [project_b_note]
    assert contents("project") == [project_b_note]
    assert run("memory", "list", "--target", "self", sender=source_a)[0] != 0
    assert run("memory", "list", "--target", "project:missing")[0] != 0

    (root / "fixture" / "bot-defaults").touch()
    save_bot = ("bot", "save", "--name", "甲助手", "--agent", "antigravity", "--text", persona_a)
    assert run(*save_bot, sender=source_a)[0] != 0
    bot_a = yi(*save_bot, "--model", "deep", "--effort", "high", "--fast")["bot_id"]
    defaults = {
        "model": "deep", "effort": "high", "fast": True,
        "extensions": {"skills": [], "mcp_servers": [], "tools": []},
    }
    assert yi("bot", "show", bot_a)["defaults"] == defaults
    assert run(*save_bot, "--id", bot_a, sender=source_a)[0] != 0
    bot_b = yi("bot", "save", "--name", "乙助手", "--agent", "antigravity", "--text", persona_b)["bot_id"]
    add(bot_a, bot_a_note)
    add(bot_b, bot_b_note)
    assert {item["target"] for item in yi("memory", "targets")["bots"]} == {bot_a, bot_b}
    scratch = next(item["id"] for item in yi("catalog")["workspaces"] if item["scratch"])

    def prompts_with_context(session):
        prompts = []
        context = None
        for event in history(session):
            if event.get("cli_injected"):
                context = event["instructions"]
            request = event.get("request", {})
            if request.get("method") == "session/prompt":
                prompts.append((context, request["params"]["prompt"][0]["text"]))
                context = None
        return prompts

    def check_wire(session, index, included, excluded, task):
        prompts = wait_for(lambda: prompts if len(prompts := prompts_with_context(session)) > index else None,
                           f"缺少 ACP 提示 {session}")
        prefix, text = prompts[index]
        assert text == task and prefix and prefix.startswith("[yi-code CLI]\n"), prompts[index]
        assert all(value in prefix for value in included), prefix
        assert all(value not in prefix for value in excluded), prefix

    def send(session, text):
        receipt = yi("session", "send", session, "--text", text)
        result = yi("session", "wait", session, receipt["message_id"], "--timeout", "8")
        assert result["state"] == "completed", result

    session_a = yi("bot", "run", workspace_a, bot_a)["session_id"]
    check_wire(session_a, 0, ["[Bot 角色设定]", persona_a, global_note, project_a_note, bot_a_note],
               [persona_b, project_b_note, bot_b_note], persona_a)
    initial = next(event for event in history(session_a) if "prompt_model" in event)
    assert [initial[k] for k in ("prompt_model", "thought_level", "speed", "mode")] == [
        "deep", "high", "priority", "full-access"], initial
    wait_for(lambda: yi("session", "show", session_a)["status"] in ("ready", "unread"), "Bot 未完成首轮")
    updated = yi("session", "config", session_a, "--model", "fast", "--effort", "low", "--speed", "default", "mode=ask")
    assert [slot["current"] for slot in updated["config"]] == ["fast", "low", "default", "ask"]
    assert yi("bot", "show", bot_a)["defaults"] == defaults
    print("Bot 首轮模型、思考程度、速度、权限和会话独立覆盖通过。", flush=True)
    assert contents("self", session_a) == [bot_a_note]
    assert contents("project", session_a) == [project_a_note]
    assert yi("memory", "targets", sender=session_a)["self"]["bot_id"] == bot_a
    agent_note = "甲助手 CLI 写入"
    add("self", agent_note, sender=session_a)
    assert contents(bot_a) == [agent_note, bot_a_note] and contents(bot_b) == [bot_b_note]
    assert memory_history(bot_a)[-1]["actor"] == "甲助手" and memory_history(bot_a)[-1]["source"] == "agent"

    session_b = yi("bot", "run", scratch, bot_b)["session_id"]
    check_wire(session_b, 0, ["[Bot 角色设定]", persona_b, global_note, bot_b_note],
               [persona_a, project_a_note, project_b_note, bot_a_note, agent_note], persona_b)
    assert contents("self", session_b) == [bot_b_note]
    assert next(event for event in history(session_b) if "prompt_model" in event)["mode"] == "full-access"
    assert yi("memory", "targets", sender=session_b)["current_project"] is None
    assert run("memory", "list", "--target", "project", sender=session_b)[0] != 0

    yi("memory", "delete", "--target", "global", "--index", "1")
    send(source_b, "普通项目会话验收")
    check_wire(source_b, 0, [project_b_note],
               [global_note, persona_a, persona_b, project_a_note, bot_a_note, bot_b_note], "普通项目会话验收")
    assert yi("session", "show", source_b)["provider_session_id"] == connected_id
    add("global", global_note)
    send(source_b, "核对后续消息")
    assert prompts_with_context(source_b)[1] == (None, "核对后续消息")
    print("同一连接首轮读取新增项目记忆、排除已删全局记忆，次轮未重复注入。", flush=True)

    project_file = Path(memory(target_a)["file"])
    assert project_file.is_relative_to(data)
    saved_project = project_file.read_bytes()
    try:
        project_file.write_bytes(b"\xff")
        sent = yi("session", "send", source_a, "--text", "记忆读取失败时暂停发送")
        failed = yi("session", "wait", source_a, sent["message_id"], "--timeout", "8")
        assert failed["state"] == "failed" and "读取记忆失败" in failed["error"], failed
        assert not prompts_with_context(source_a)
    finally:
        project_file.write_bytes(saved_project)
    send(source_a, "恢复记忆后重试")
    check_wire(source_a, 0, [project_a_note, global_note], [project_b_note, bot_a_note], "恢复记忆后重试")
    print("跨项目、Bot 专属记忆和全局对话隔离通过，已核对原始 ACP 角色与记忆。", flush=True)

    send(session_a, "重启前会话记录")
    before = {scope: contents(scope) for scope in ("global", target_a, target_b, bot_a, bot_b)}
    history_before = memory_history()
    saved = {bot: yi("bot", "show", bot) for bot in (bot_a, bot_b)}
    provider_id = yi("session", "show", session_a)["provider_session_id"]
    assert provider_id and Path(memory()["file"]).is_relative_to(data)
    handle = restart_app()
    assert {scope: contents(scope) for scope in before} == before
    assert memory_history() == history_before
    assert {bot: yi("bot", "show", bot) for bot in saved} == saved
    assert yi("session", "show", session_a)["provider_session_id"] == provider_id
    assert contents("self", session_a) == [agent_note, bot_a_note]
    yi("session", "connect", session_a)
    wait_for(lambda: any(event.get("history_replayed") for event in history(session_a)), "重启后未回放会话历史")
    wait_for(lambda: (result := run("session", "read", session_a))[0] == 0 and any(
        item["role"] == "user" and item["text"] == "重启前会话记录" for item in result[1]["result"]
    ), "重启后 CLI 未读到历史消息")
    assert any(event.get("request", {}).get("method") == "session/load" and
               event["request"]["params"]["sessionId"] == provider_id for event in history(session_a))
    next_prompt = len(prompts_with_context(session_a))
    send(session_a, "重启后继续对话")
    resumed = [event for event in history(session_a) if "prompt_model" in event][-1]
    assert [resumed[k] for k in ("prompt_model", "thought_level", "speed", "mode")] == [
        "fast", "low", "default", "ask"], resumed
    check_wire(session_a, next_prompt, [persona_a, global_note, project_a_note, bot_a_note, agent_note],
               [persona_b, project_b_note, bot_b_note], "重启后继续对话")
    print("工作台重启后记忆、变更历史、Bot 配置、会话历史和角色注入均通过。", flush=True)

    yi("memory", "delete", "--target", "global", "--index", "1")
    window = Application(backend="uia").connect(handle=handle).window(handle=handle)

    def invoke(title):
        control = window.child_window(title=title, control_type="Button", found_index=0)
        control.wait("exists enabled", timeout=8)
        control.invoke()

    invoke("记忆中心")
    history_tab = window.child_window(title="历史记录", control_type="TabItem")
    history_tab.wait("exists enabled", timeout=8)
    history_tab.select()
    invoke("恢复")
    wait_for(lambda: contents() == [global_note], "删除的记忆未恢复")
    restored = memory_history()[-1]
    assert (restored["action"], restored["after"], restored["source"]) == ("restore", global_note, "manual")
    restart_app()
    assert contents() == [global_note] and memory_history()[-1] == restored
    print("桌面恢复删除的记忆并在重启后保留正文和恢复历史。", flush=True)


def check_group(project, data, fixture, run, yi, history, restart_app):
    import win32con
    import win32gui

    def rejected(*args, error, sender=None):
        code, body = run("group", *args, sender=sender)
        assert code == 1 and body["ok"] is False and error in body["error"], (args, code, body)

    yi("project", "add", str(project))
    workspace = yi("workspace", "create", str(project), "--name", "群聊验收")["id"]
    scratch = next(item["id"] for item in yi("catalog")["workspaces"] if item["scratch"])
    name = "独立桌面群聊验收"
    assert yi("group", "list", "--workspace", workspace) == []
    created = yi("group", "create", workspace, "--name", name, "--agent", "antigravity", "--member", "甲")
    group_id = created["group_id"]
    first = created["member_id"]
    persona = "担任群内的独立复核员"
    (fixture / "bot-defaults").touch()
    save_bot = ("bot", "save", "--name", "复核员", "--agent", "antigravity", "--text", persona)
    bot = yi(*save_bot, "--model", "deep", "--effort", "high", "--fast")["bot_id"]
    added = yi("group", "add", group_id, "--bot", bot, "--member", "乙")
    second = added["member_id"]
    members = {first: "甲", second: "乙"}
    assert group_id and first and second and first != second and added["group_id"] == group_id, (created, added)

    def group(action, *args, sender=None):
        return yi("group", action, group_id, *args, sender=sender)

    def read(limit="20"):
        return group("read", "--limit", limit)

    def roster():
        entries = group("show")["members"]
        assert all(member["agent"] == "Antigravity" and member["bot_id"] == (
            bot if member["slug"] == second else None
        ) for member in entries), entries
        return {member["slug"]: member["name"] for member in entries}

    def send(text, targets, *args, sender=None):
        receipt = group("send", "--text", text, *args, sender=sender)
        assert receipt["group_id"] == group_id and receipt["round_id"], receipt
        assert sorted(receipt["members"]) == sorted(targets), (text, list(targets), receipt)
        return receipt["round_id"]

    def check_status(expected_states, rounds):
        status = group("status")
        assert status["group_id"] == group_id and status["rounds"] == rounds, status
        assert {member["member_id"]: member["state"] for member in status["members"]} == expected_states, status
        assert {member["member_id"]: member["name"] for member in status["members"]} == members, status

    def replies(round_id, expected_states):
        def matching_round():
            for item in read():
                if item["id"] == round_id:
                    states = {reply["slug"]: reply["state"] for reply in item["replies"]}
                    assert states.keys() == expected_states.keys() and len(item["replies"]) == len(states), item
                    if states == expected_states:
                        return item
            return None

        return wait_for(matching_round, f"群聊轮次 {round_id} 未达到预期状态 {expected_states}")

    def check_echo(item, text, sender):
        assert item["text"] == text and item["sender"] == sender, item
        for reply in item["replies"]:
            assert reply["name"] == members[reply["slug"]], reply
            assert reply["text"].endswith("流式后段 · " + text) and not reply["error"], reply

    def check_delivery(text, targets, *args, prompt=None):
        round_id = send(text, targets, *args)
        item = replies(round_id, dict.fromkeys(targets, "completed"))
        check_echo(item, text if prompt is None else prompt, "我")
        assert read("1") == [item], item

    def received_prompt(events, text):
        return any(
            event.get("request", {}).get("method") == "session/prompt"
            and event["request"]["params"]["prompt"][0]["text"] == text for event in events
        )

    def wait_for_prompt(slug, text, since=0):
        wait_for(lambda: received_prompt(history(slug)[since:], text), f"模拟成员 {slug} 未收到群聊任务 {text}")

    def start_discussion(text):
        round_id = send(f"@讨论 {text}", members)
        queued = dict.fromkeys(members, "queued")
        queued[first] = "running"
        item = replies(round_id, queued)
        assert item["sequential"] and item["text"] == text and item["sender"] == "我", item
        assert [reply["slug"] for reply in item["replies"]] == list(members), item
        wait_for_prompt(first, text)
        for slug in list(members)[1:]:
            assert not received_prompt(history(slug), text), (slug, item)
        return round_id

    shown = group("show")
    summary = {"group_id": group_id, "workspace_id": workspace, "name": name, "host": None, "member_count": 2}
    assert all(shown[key] == value for key, value in summary.items()) and roster() == members, shown
    assert yi("group", "list", "--workspace", workspace) == [summary]
    assert yi("group", "list", "--workspace", scratch) == []
    def member(action, slug, *args):
        return yi("group", "member", action, group_id, slug, *args)

    group("host", first)
    assert group("show")["host"] == first
    group("host", "--clear")
    assert group("show")["host"] is None
    member("rename", second, "--name", "乙 助手")
    assert member("show", second)["nickname"] == "乙 助手"
    member("rename", second, "--name", "乙")
    assert member("config", first, "--model", "deep")["config"][0]["current"] == "deep"
    assert member("show", first)["config"][0]["current"] == "deep"
    group("open")
    assert yi("status")["group_id"] == group_id
    group("draft", "--text", "@乙 草稿 🌏")
    assert group("draft")["text"] == "@乙 草稿 🌏"
    member("open", first)
    assert yi("status")["session_id"] == first
    group("close")
    assert yi("status")["group_id"] is None
    assert group("draft")["text"] == "@乙 草稿 🌏"
    assert group("draft", "--clear")["text"] == ""
    rejected("member", "show", group_id, first, sender=second, error="由用户")
    rejected("draft", group_id, sender=first, error="由用户")
    rejected("host", group_id, "not-a-member", error="不是群成员")
    rejected("wait", group_id, group_id, "--timeout", "0", error="找不到指定群聊轮次")
    print("群聊打开、成员管理、主持人切换、连接配置、草稿和托管权限通过。", flush=True)
    assert read() == []
    idle = dict.fromkeys(members, "idle")
    check_status(idle, 0)
    broadcast = "群聊广播验收 · 中文 🌏"
    check_delivery(f"  {broadcast}  ", members, prompt=broadcast)
    assert [slot["current"] for slot in member("show", second)["config"]] == ["deep", "high", "priority", "full-access"]
    assert member("show", first)["config"][-1]["current"] == "ask"
    yi(*save_bot, "--id", bot, "--model", "fast", "--effort", "low", "--fast", "false")
    direct = "@甲 按成员标识发送"
    check_delivery(direct, [second], "--to", second)
    assert [slot["current"] for slot in member("show", second)["config"]] == ["fast", "low", "default", "full-access"]
    print("群内 Bot 首轮和重连默认完全访问，普通成员使用全局权限。", flush=True)
    mention = "按中文名称发送"
    check_delivery(f"@甲 {mention}", [first], prompt=mention)
    assert read("1")[0]["mentions"] == "@甲"
    for slug, member_name in members.items():
        trace = history(slug)
        assert any("start" in event and Path(event["start"]).resolve() == project for event in trace), trace
        contexts = [event["group_context"] for event in trace if "group_context" in event]
        instructions = next(event["instructions"] for event in trace if event.get("cli_injected"))
        assert (persona in instructions) == (slug == second), instructions
        assert all(persona not in context for context in contexts), contexts
        assert len(contexts) == 2 and all(
            f"群名：{name} ({group_id})\n你的身份：{member_name}\n" in context for context in contexts
        ), contexts
        latest_context = contexts[-1].splitlines()
        assert f"我：{broadcast}" not in latest_context, contexts[-1]
        if slug == first:
            assert f"我：@乙 {direct}" in latest_context, contexts[-1]

    before = read()
    rejected("send", group_id, "--text", "@不存在", error="找不到指定成员")
    rejected("send", group_id, "--text", "互斥参数", "--to", first, "--all", error="--all 和 --to 不能同时使用")
    rejected("delete", group_id, error="--confirm")
    outsider = yi("session", "new", workspace, "--agent", "antigravity", "--name", "群外会话")["session_id"]
    side = yi("session", "list", "--workspace", workspace, "--side-chat")
    assert all(s["side_chat"] for s in side) and outsider in {s["id"] for s in side}
    assert yi("group", "list", "--workspace", workspace, sender=outsider) == [summary]
    assert yi("group", "list", sender=second) == [summary]
    assert yi("group", "read", group_id, sender=outsider) == before
    assert yi("group", "read", group_id, sender=second) == before
    managed_group = yi("group", "create", workspace, "--name", "托管建群验收", "--agent", "antigravity", "--member", "主", "--host", sender=outsider)
    managed_gid, managed_first = managed_group["group_id"], managed_group["member_id"]
    managed_second = yi("group", "add", managed_gid, "--agent", "antigravity", "--member", "副", sender=outsider)["member_id"]
    assert yi("group", "show", managed_gid, sender=outsider)["host"] == managed_first
    assert yi("group", "member", "config", managed_gid, managed_first, "--model", "deep", sender=outsider)["config"][0]["current"] == "deep"
    rejected("member", "config", managed_gid, managed_first, "--permission", "full-access", sender=outsider, error="由用户在应用或普通终端中执行")
    rejected("delete", managed_gid, "--confirm", sender=outsider, error="由用户在应用或普通终端中执行")
    managed_round = yi("group", "send", managed_gid, "--text", "@讨论 托管会话建群开题", sender=outsider)["round_id"]
    assert yi("group", "wait", managed_gid, managed_round, "--timeout", "8", sender=outsider)["state"] == "completed"
    yi("group", "delete", managed_gid, "--confirm")
    rejected("create", workspace, "--name", "成员禁建群", "--agent", "antigravity", sender=first, error="群成员会话")
    rejected("add", group_id, "--agent", "antigravity", sender=first, error="群成员会话")
    rejected("send", group_id, "--text", "空闲成员发送", "--to", first, sender=second, error="当前群聊轮次内")
    rejected("stop", group_id, sender=first, error="由用户在应用或普通终端中执行")
    rejected("delete", group_id, "--confirm", sender=first, error="由用户在应用或普通终端中执行")
    for slug in members:
        code, failure = run("session", "show", slug)
        assert code != 0 and "群成员会话请通过 group 命令访问" in failure["error"], failure
    assert read() == before and roster() == members
    print("群聊筛选、默认全员、成员标识与中文点名、ACP 角色与上下文、托管会话权限通过。", flush=True)

    relay = send("@甲 群内接力验收", [first])
    relay_result = group("wait", relay, "--timeout", "8")
    assert relay_result["state"] == "completed" and len(relay_result["related"]) == 2, relay_result
    wait_for_prompt(first, "已完成核对")
    wait_for(lambda: group("status")["members"][0]["state"] == "idle", "接力未完成")
    chain = read()[len(before):]
    assert len(chain) == 3 and chain[0]["id"] == relay, chain
    assert [r["sender"] for r in chain] == ["我", "甲", "乙"], chain
    assert [r["mentions"] for r in chain] == ["@甲", "@乙", "@甲"], chain
    assert [r["replies"][0]["slug"] for r in chain] == [first, second, first], chain
    assert all(r["replies"][0]["state"] == "completed" for r in chain), chain
    assert all(r["delegated_by"] == relay and r["via_reply"] for r in chain[1:]), chain
    print("群成员回复开头互相点名、分段输出、回点和防循环通过。", flush=True)

    added_host = group("add", "--agent", "antigravity", "--member", "丙", "--host")
    host = added_host["member_id"]
    members[host] = "丙"
    assert added_host["group_id"] == group_id and group("show")["host"] == host and roster() == members
    rejected("send", group_id, "--text", "空闲主持人分派", "--to", second, sender=host, error="当前群聊轮次内")

    parent_text = "队列等待"
    parent = send(parent_text, [host], "--to", host)
    parent_gate = fixture / "continue-queue"
    delegate_gate = fixture / "continue-compact"
    slow_text = "紧凑模式验收"
    try:
        wait_for_prompt(host, parent_text)
        personal = send("@我 请确认计划", [], sender=host)
        personal_message = replies(personal, {})
        assert personal_message["mentions"] == "@我" and personal_message["text"] == "请确认计划"
        assert personal_message["sender"] == members[host]
        assert group("mentions")[0]["unread"] and yi("group", "mentions")[0]["group_id"] == group_id
        assert not group("mentions", "--clear")[0]["unread"] and not yi("group", "mentions")
        assert group("wait", parent, "--timeout", "0")["state"] == "running"
        assert group("wait", parent, "--timeout", "1")["timed_out"]
        rejected("send", group_id, "--text", "主持人广播", "--all", sender=host, error="指定其他群成员")
        rejected("send", group_id, "--text", "主持人分派给自己", "--to", host, sender=host, error="不能点名自己")
        delegated_text = "主持人分派给乙的任务"
        delegated = send(delegated_text, [second], "--to", second, sender=host)
        delegated_round = replies(delegated, {second: "completed"})
        assert delegated_round["delegated_by"] == parent and not delegated_round["summary"], delegated_round
        check_echo(delegated_round, delegated_text, members[host])
        replies(parent, {host: "running"})
        assert not any(item["summary"] for item in read())
        slow_delegate = send(slow_text, [first], "--to", first, sender=host)
        wait_for_prompt(first, slow_text)
        parent_gate.touch()
        check_echo(replies(parent, {host: "completed"}), parent_text, "我")
        pending_delegate = replies(slow_delegate, {first: "running"})
        assert pending_delegate["delegated_by"] == parent and not pending_delegate["summary"], pending_delegate
        assert not any(item["summary"] for item in read())
    finally:
        parent_gate.touch()
        delegate_gate.touch()
    check_echo(replies(slow_delegate, {first: "completed"}), slow_text, members[host])
    summary_round = wait_for(lambda: next((item for item in read() if item["summary"]), None), "群聊未生成主持人汇总轮次")
    assert summary_round["delegated_by"] == parent and summary_round["sender"] == "群聊", summary_round
    assert summary_round["text"].startswith("请汇总本轮任务的结果。") and all(
        f"{members[slug]}：" in summary_round["text"] for slug in (first, second)
    ), summary_round
    summary_result = replies(summary_round["id"], {host: "completed"})
    assert group("wait", parent)["related"][-1] == summary_result
    check_echo(summary_result, summary_round["text"], "群聊")
    assert [item for item in read() if item["summary"]] == [summary_result]
    summary_context = [event["group_context"] for event in history(host) if "group_context" in event][-1]
    assert "你是主持人。本轮仅汇总各成员的结果和未完成事项。" in summary_context, summary_context
    assert all(f"{members[slug]}：流式前段 · " in summary_context for slug in (first, second)), summary_context
    print("主持人分派两项任务，等待原轮和全部分派任务完成后只生成一次汇总。", flush=True)

    discussion_text = "合成流式回复"
    try:
        discussion_id = start_discussion(discussion_text)
        previous_pid = history(first)[-1]["pid"]
        def check_without_window():
            assert group("wait", discussion_id, "--timeout", "0")["state"] == "running"
            assert yi("status")["background"]
            assert group("status")["members"][0]["state"] == "running"
            rejected("open", group_id, error="需要打开 yi-code 窗口")
            group("draft", "--text", "后台群草稿")
        with ThreadPoolExecutor(max_workers=1) as worker:
            waiting = worker.submit(group, "wait", discussion_id, "--timeout", "4")
            time.sleep(.3)
            restart_app(check_without_window)
            progress = waiting.result(timeout=8)
            assert progress["timed_out"] and progress["state"] == "running", progress
        assert not yi("status")["background"]
        assert group("draft")["text"] == "后台群草稿"
        group("draft", "--clear")
        wait_for(lambda: "流式前段" in read("1")[0]["replies"][0]["text"], "未接回群聊首位成员")
        assert history(first)[-1]["pid"] == previous_pid
        assert sum(received_prompt([event], discussion_text) for event in history(first)) == 1
    finally:
        (fixture / "continue-stream").touch()
    discussion = replies(discussion_id, dict.fromkeys(members, "completed"))
    check_echo(discussion, discussion_text, "我")
    for previous, current in zip(discussion["replies"], discussion["replies"][1:]):
        assert 0 < previous["finished"] <= current["seen"] < current["finished"], discussion
        context = [event["group_context"] for event in history(current["slug"]) if "group_context" in event][-1]
        assert f"{previous['name']}：流式前段 · " in context, context
    print("@讨论 按成员顺序执行，后续成员收到上一位成员的回复作为上下文。", flush=True)

    saved_history = data / "group-chats" / f"{group_id}.json"
    assert saved_history.is_file(), saved_history
    completed_before_restart = read()
    pending_text = "取消等待回复"
    pending_id = start_discussion(pending_text)
    acp_sessions = {}
    for slug in members:
        state = json.loads((fixture / f"{slug}.json").read_text(encoding="utf-8"))
        trace = history(slug)
        prompts = [event["request"]["params"]["sessionId"] for event in trace
                   if event.get("request", {}).get("method") == "session/prompt"]
        assert state["id"] and prompts and set(prompts) == {state["id"]}, (slug, state, prompts)
        acp_sessions[slug] = (state["id"], len(trace))
    idle = dict.fromkeys(members, "idle")
    restored_window = restart_app()
    assert group("show")["host"] == host and roster() == members
    pending = replies(pending_id, {**dict.fromkeys(members, "queued"), first: "running"})
    assert pending["sequential"] and pending["text"] == pending_text, pending
    check_status({**dict.fromkeys(members, "queued"), first: "running"}, len(completed_before_restart) + 1)
    group("stop")
    stopped = replies(pending_id, dict.fromkeys(members, "cancelled"))
    assert read() == completed_before_restart + [stopped]
    check_status(idle, len(completed_before_restart) + 1)
    restarted_text = "@甲 重启后继续群聊"
    check_delivery(restarted_text, members, "--all")
    for slug, (acp_id, previous_events) in acp_sessions.items():
        requests = [event["request"] for event in history(slug)[previous_events:] if "request" in event]
        restored = [request["params"]["sessionId"] for request in requests
                    if request["method"] in ("session/load", "session/resume")]
        prompts = [(request["params"]["sessionId"], request["params"]["prompt"][0]["text"])
                   for request in requests if request["method"] == "session/prompt"]
        assert restored == ([] if slug == first else [acp_id]) and prompts == [(acp_id, restarted_text)], (
            members[slug], acp_id, restored, prompts,
            [(e["pid"], e["request"]["method"]) for e in history(slug)[previous_events:] if "request" in e],
        )
    assert read()[:-1] == completed_before_restart + [stopped]
    print("重启后接回运行中的群聊讨论，可以继续、停止或发新任务，历史和队列顺序正确。", flush=True)

    held = "取消等待回复"
    trace_offsets = {slug: len(history(slug)) for slug in members}
    round_id = send(held, members, "--all")
    running = dict.fromkeys(members, "running")
    replies(round_id, running)
    rounds = len(completed_before_restart) + 3
    check_status(running, rounds)
    for slug in members:
        wait_for_prompt(slug, held, trace_offsets[slug])
    rejected("send", group_id, "--text", "@全体 广播", sender=second, error="不能点名自己或广播")
    followup = send("@乙 广播轮次内点名", [second], sender=first)
    assert replies(followup, {second: "queued"})["delegated_by"] == round_id
    rejected("send", group_id, "--text", "重复点名", "--to", second, sender=first, error="本轮已点名")
    rounds += 1
    rejected("delete", group_id, "--confirm", error="正在运行")
    stopped = group("stop", "--member", first)
    assert stopped["accepted"], stopped
    replies(round_id, {**running, first: "cancelled"})
    check_status({**running, first: "idle"}, rounds)
    rejected("delete", group_id, "--confirm", error="正在运行")
    stopped = group("stop")
    assert stopped["accepted"], stopped
    replies(round_id, dict.fromkeys(members, "cancelled"))
    check_status(idle, rounds)
    for slug in members:
        wait_for(lambda: any(event.get("request", {}).get("method") == "session/cancel"
                             for event in history(slug)[trace_offsets[slug]:]),
                 f"模拟成员 {slug} 未收到 ACP 停止请求")
    check_delivery("停止后继续群聊", members, "--all")
    check_delivery("默认交由主持人", [host])
    host_group_mention = "有主持人时点名甲"
    check_delivery(f"  @甲 {host_group_mention}", [first], prompt=host_group_mention)
    print("有主持人时的默认定向、中文点名和显式全员广播通过。", flush=True)
    group("remove", host)
    del members[host]
    assert group("show")["host"] is None and roster() == members
    code, failure = run("session", "show", host)
    assert code != 0 and "找不到指定会话" in failure["error"], failure
    check_delivery("移除主持人后恢复默认全员", members)
    approval = send("取消审批", [first], "--to", first)
    assert group("wait", approval, "--timeout", "8")["state"] == "awaiting_approval"
    request = member("show", first)["approvals"][0]["id"]
    rejected("member", "approve", group_id, first, request, "fixture-allow", sender=first, error="由用户")
    assert member("approve", first, request, "fixture-reject")["confirmation_requested"]
    def approval_window():
        dialogs = []
        def inspect(hwnd, _):
            if (win32gui.GetWindow(hwnd, win32con.GW_OWNER) == restored_window
                    and win32gui.GetClassName(hwnd) == "#32770" and win32gui.GetWindowText(hwnd) == "Warning"):
                dialogs.append(hwnd)
        win32gui.EnumWindows(inspect, None)
        return next(iter(dialogs), None)

    prompt = wait_for(approval_window, "群成员审批未弹出确认框")
    def cancel_button():
        buttons = []
        def inspect(hwnd, _):
            if win32gui.GetClassName(hwnd) == "Button" and win32gui.GetWindowText(hwnd) == "取消":
                buttons.append(hwnd)
        win32gui.EnumChildWindows(prompt, inspect, None)
        return next(iter(buttons), None)

    cancel = wait_for(cancel_button, "未找到取消按钮")
    win32gui.PostMessage(cancel, win32con.BM_CLICK, 0, 0)
    wait_for(lambda: not win32gui.IsWindow(prompt), "取消群成员审批确认")
    assert member("show", first)["approvals"][0]["id"] == request
    group("stop")
    assert group("wait", approval, "--timeout", "8")["state"] == "cancelled"
    failed = send("模拟断开", [first], "--to", first)
    assert replies(failed, {first: "failed"})["replies"][0]["error"]
    assert group("wait", failed)["state"] == "failed"
    check_delivery("断开后重新发送", [first], "--to", first)
    code, failure = run("bot", "delete", bot, "--confirm")
    assert code != 0 and "群成员" in failure["error"], failure
    group("delete", "--confirm")
    yi("bot", "delete", bot, "--confirm")
    assert yi("group", "list", "--workspace", workspace) == []
    assert not saved_history.exists(), saved_history
    rejected("show", group_id, error="找不到")
    rejected("read", group_id, error="找不到")
    for slug in members:
        code, failure = run("session", "show", slug)
        assert code != 0 and "找不到指定会话" in failure["error"], failure
    print("群聊运行中删除保护、指定停止、全群停止、移除和删除通过。", flush=True)


def save_once(yi, name, target, value, text):
    once = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 4))
    return yi("schedule", "save", "--name", name, "--once", once, target, value, "--text", text)


def wait_schedule_run(yi, task, source):
    def latest():
        current = yi("schedule", "show", task["id"])
        return current if current["run_count"] > task["run_count"] else None

    current = wait_for(latest, f"{task['name']} 未产生新的运行记录")
    record = current["runs"][0]
    assert current["runs"][1:] == task["runs"], current
    assert record["source"] == source and record["status"] == "launched", record
    return current


def check_schedule(yi, prompts, data, restart_app=None):
    def check_run(task, source):
        task_id = task["id"]
        direct = None
        if source == "manual":
            receipt = yi("schedule", "run", task_id)
            direct = receipt.get("run")
            assert direct or receipt.get("queued") is True, receipt

        current = wait_schedule_run(yi, task, source)
        record = current["runs"][0]
        if source == "manual":
            assert receipt["run_id"] == record["id"], receipt
        assert record["id"] == record["message_id"], record
        if direct:
            assert direct == record, (direct, record)
        session = record["session_id"]
        count = sum(run["session_id"] == session for run in current["runs"])
        wait_for(lambda: prompts(session).count(task["prompt"]) >= count, f"模拟端未收到定时任务 {record}")
        reply = yi("session", "wait", session, record["message_id"], "--timeout", "8")
        assert reply["state"] == "completed" and reply["replies"][-1] == "流式后段 · " + task["prompt"], reply
        return current

    def check_manual(name, reuse):
        task = yi("schedule", "save", "--name", name, "--every", "60", "--agent", "antigravity",
                  "--reuse-session", str(reuse).lower(), "--model", "deep", "--text", name)
        first = check_run(task, "manual")
        second = check_run(first, "manual")
        newest, previous = second["runs"]
        assert newest["id"] != previous["id"] and newest["message_id"] != previous["message_id"], second
        assert (newest["session_id"] == previous["session_id"]) == reuse, second
        assert prompts(newest["session_id"]) == [name] * (2 if reuse else 1), second
        return newest["session_id"]

    check_manual("每次新建" * 20, False)
    session = check_manual("复用会话", True)
    task = save_once(yi, "指定会话", "--session", session, "自动触发")
    fired = check_run(task, "scheduled")
    assert fired["runs"][0]["session_id"] == session and fired["run_count"] == 1, fired
    assert not fired["enabled"] and fired["next_run_at"] is None, fired
    print("手动触发、指定模型、新建与复用会话、一次性自动触发通过。", flush=True)

    if restart_app is not None:
        check_schedule_recovery(yi, prompts, data, restart_app, task, fired, session)

    invalid = yi("schedule", "save", "--name", "配置失败", "--every", "60", "--agent", "antigravity",
                 "--model", "denied", "--text", "配置失败时不可发送")
    receipt = yi("schedule", "run", invalid["id"])
    failed, = wait_for(lambda: yi("schedule", "show", invalid["id"])["runs"], "配置失败未记录")
    assert failed["id"] == receipt["run_id"] and failed["status"] == "failed", failed
    assert not prompts("sched-" + failed["id"].replace("-", ""))

    bot = yi("bot", "save", "--name", "巡检员", "--agent", "antigravity", "--text", "协助检查")
    bot_task = yi("schedule", "save", "--name", "定时助手", "--every", "60", "--bot", bot["bot_id"], "--text", "复核")
    receipt = yi("schedule", "run", bot_task["id"])
    run, = wait_for(lambda: yi("schedule", "show", bot_task["id"])["runs"], "Bot 未触发")
    assert run["status"] == "launched" and run["id"] == run["message_id"] == receipt["run_id"], run
    reply = yi("session", "wait", run["session_id"], run["message_id"], "--timeout", "8")
    assert reply["state"] == "completed" and "复核" in reply["replies"][-1], reply

    group = yi("group", "create", "scratch", "--name", "定时群聊", "--agent", "antigravity", "--member", "甲")
    group_id = group["group_id"]
    task = yi("schedule", "save", "--name", "定时讨论", "--every", "60", "--group", group_id, "--text", "进度汇总")
    receipt = yi("schedule", "run", task["id"])
    run, = wait_for(lambda: yi("schedule", "show", task["id"])["runs"], "群聊未触发")
    assert run["status"] == "launched" and run["group_id"] == group_id, run
    assert run["id"] == run["round_id"] == receipt["run_id"], run
    assert yi("group", "wait", group_id, run["round_id"], "--timeout", "8")["state"] == "completed"
    latest, = yi("group", "read", group_id, "--limit", "1")
    assert latest["id"] == run["round_id"] and latest["text"] == "进度汇总", latest
    assert latest["replies"][0]["text"].endswith("流式后段 · 进度汇总"), latest
    print("模型配置失败阻止投递、Bot 和群聊定时分发通过。", flush=True)


def check_schedule_handoff(fixture, yi, history, prompts, open_app, close_app, cli, env):
    # 定时会话和首位群成员共用流式闸门，只有批次 Bot 在无窗口宿主上放行。
    stream_gate = fixture / "continue-stream"
    bot_gate = fixture / "continue-queue"
    (fixture / "bot-defaults").touch()
    batch = "定时复核"
    text = "合成流式回复"
    group = yi("group", "create", "scratch", "--name", "交接讨论", "--agent", "antigravity", "--member", "甲")
    group_id = group["group_id"]
    first = group["member_id"]
    second = yi("group", "add", group_id, "--agent", "antigravity", "--member", "乙")["member_id"]

    def check_once(fired):
        current = yi("schedule", "show", fired["id"])
        assert current["run_count"] == 1 and current["runs"] == fired["runs"], current
        assert not current["enabled"] and current["next_run_at"] is None, current

    def check_running(job):
        slug = job["session_id"]
        wait_for(lambda: yi("session", "show", slug)["status"] == "running", f"会话未进入运行状态 {slug}")
        result = yi("session", "wait", slug, job["message_id"], "--timeout", "0")
        assert result["state"] == "running", result
        partial = wait_for(lambda: yi("session", "read", slug, "--search", "流式前段"), f"未接回流式前段 {slug}")
        assert [(row["role"], row["text"]) for row in partial] == [("assistant", "流式前段 · ")], partial

    def check_pending():
        check_once(fired)
        check_once(discussion)
        check_running(record)
        assert not yi("session", "queue", source), yi("session", "queue", source)
        steered = yi("session", "wait", source, notification, "--timeout", "0")
        assert steered["state"] == "running" and steered["steered"] is True, steered
        assert prompts(source) == [text], prompts(source)
        round_id = discussion["runs"][0]["id"]

        def streaming():
            progress = yi("group", "wait", group_id, round_id, "--timeout", "0")
            return progress if "流式前段" in progress["replies"][0]["text"] else None

        progress = wait_for(streaming, f"群聊首位成员未恢复流式回复 {round_id}")
        assert progress["state"] == "running", progress
        states = [(r["slug"], r["state"]) for r in progress["replies"]]
        assert states == [(first, "running"), (second, "queued")], progress
        assert prompts(first) == [text] and not prompts(second)

    def check_engine_schedule():
        status = yi("status")
        assert status["background"] is True, status
        check_running(record)
        check_running(bot_job)
        assert not yi("session", "queue", source), "Bot 完成前已回传"
        bot_gate.touch()
        wait_for(
            lambda: yi("session", "wait", source, notification, "--timeout", "0").get("steered") is True,
            "批次结果未自动插入定时会话",
        )
        for job, prompt in jobs:
            check_archived_helper(yi, source, job, prompt)

        task = save_once(yi, "无窗口定时讨论", "--group", group_id, "@讨论 " + text)
        discussion = wait_schedule_run(yi, task, "scheduled")
        launched, = discussion["runs"]
        assert launched["group_id"] == group_id and launched["round_id"] == launched["id"], launched
        return discussion

    try:
        assert not yi("status")["background"]
        task = save_once(yi, "桌面定时分派", "--agent", "antigravity", text)
        fired = wait_schedule_run(yi, task, "scheduled")
        record, = fired["runs"]
        assert record["id"] == record["message_id"], record
        source = record["session_id"]
        wait_for(lambda: prompts(source) == [text], "桌面定时会话未开始")
        helper, bot_job = start_mixed_batch(yi, prompts, source, batch)
        jobs = ((helper, "检查接口"), (bot_job, "队列等待"))
        check_archived_helper(yi, source, helper, "检查接口")
        closed = yi("session", "batch-close", batch, sender=source)
        notification = closed["notification_id"]
        assert closed["closed"] and closed["task_count"] == len(jobs), closed
        assert notification == helper["notification_id"] == bot_job["notification_id"], closed
        check_running(record)
        check_running(bot_job)
        close_app()
        with MCP_SMOKE.engine_host(cli, fixture.parent, env, handoff=True) as engine:
            discussion = check_engine_schedule()
            check_pending()
            print("无窗口宿主接管定时会话，批次回传已排队，定时讨论首位成员正在回复。", flush=True)
            assert engine.poll() is None, ("yi serve 提前退出", engine.returncode)
            open_app()
        assert yi("status")["background"] is False
        check_pending()
    finally:
        bot_gate.touch()
        stream_gate.touch()

    reply = yi("session", "wait", source, record["id"], "--timeout", "8")
    assert reply["state"] == "completed" and reply["replies"] == [
        "流式前段 · ",
        "流式后段 · " + text + "已汇总协作结果",
    ], reply
    summary = yi("session", "wait", source, notification, "--timeout", "8")
    assert (
        summary["state"] == "completed"
        and summary["steered"] is True
        and summary["replies"] == reply["replies"]
    ), summary
    round_id = discussion["runs"][0]["id"]
    result = yi("group", "wait", group_id, round_id, "--timeout", "8")
    assert result["state"] == "completed", result
    item, = yi("group", "read", group_id)
    assert item["id"] == round_id and item["sequential"] and item["text"] == text, item
    assert [r["slug"] for r in item["replies"]] == [first, second], item
    for reply in item["replies"]:
        assert reply["state"] == "completed" and reply["text"].endswith("流式后段 · " + text), reply
        assert prompts(reply["slug"]) == [text], reply
    context, = [e["group_context"] for e in history(second) if "group_context" in e]
    assert "甲：流式前段 · " in context, context

    event, = notification_events(prompts, source)
    assert event["event"] == "yi.session.result" and event["event_id"] == notification, event
    assert event["source_session_id"] == source and event["batch"] == batch, event
    assert [t["message_id"] for t in event["tasks"]] == [job["message_id"] for job, _ in jobs], event
    for (job, prompt), entry in zip(jobs, event["tasks"], strict=True):
        assert entry["session_id"] == job["session_id"] and entry["state"] == "completed", entry
        assert entry["summary"].endswith(prompt) and prompts(job["session_id"]) == [prompt], entry
        check_archived_helper(yi, source, job, prompt)
    assert len(prompts(source)) == 2 and not yi("session", "queue", source)
    for slug in (source, bot_job["session_id"], first):
        assert len({e["pid"] for e in history(slug)}) == 1, f"交接时模拟 ACP 重启 {slug}"
    check_once(fired)
    check_once(discussion)
    print("定时任务双向交接、各触发一次、单轮顺序讨论、单次批次回传和助手归档回读通过。", flush=True)


def check_schedule_recovery(yi, prompts, data, restart_app, task, fired, session):
    # 在独立数据目录还原两个退出时点。第一项已出队但未记账，第二项刚推进计划。
    delivered = fired["runs"][0]
    pending_id = str(uuid.uuid4())
    queues_file = data / "library" / "queued-messages.json"

    def interrupt():
        path = data / "schedules.json"
        schedules = json.loads(path.read_text(encoding="utf-8"))
        saved = next(item for item in schedules["tasks"] if item["id"] == task["id"])
        saved["runs"].clear()
        snapshot = dict(task_id=task["id"], name=task["name"], target=task["target"],
                        source="scheduled", started_at=delivered["started_at"])
        schedules["pending"] = [dict(snapshot, id=delivered["id"], prompt=task["prompt"]),
                                dict(snapshot, id=pending_id, prompt="中断后继续")]
        path.write_text(json.dumps(schedules), encoding="utf-8")
        queues = json.loads(queues_file.read_text(encoding="utf-8"))
        queues["scheduled_receipts"] = {delivered["id"]: session}
        queues_file.write_text(json.dumps(queues), encoding="utf-8")

    restart_app(interrupt)
    wait_for(lambda: yi("schedule", "show", task["id"])["run_count"] == 2, "恢复运行记录")
    recovered = yi("schedule", "show", task["id"])["runs"]
    assert [r["id"] for r in recovered] == [pending_id, delivered["id"]], recovered
    assert yi("session", "wait", session, pending_id, "--timeout", "8")["state"] == "completed"
    assert prompts(session).count(task["prompt"]) == prompts(session).count("中断后继续") == 1
    assert not json.loads(queues_file.read_text(encoding="utf-8")).get("scheduled_receipts")
    print("重启后补写已投递消息的记录，未投递任务只执行一次。", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, default=APP,
                        help="启用 acp-smoke 的工作台路径。--headless 也可以直接指定 yi.exe")
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--headless", action="store_true", help="用 yi serve 验收配置、协作、通知、归档和调度")
    scope.add_argument("--handoff", action="store_true", help="验收无窗口宿主和桌面的双向接管")
    scope.add_argument("--watch", action="store_true", help="验收两种宿主的会话订阅、独立观察窗口及主聊天连接、配置、队列和归档")
    scope.add_argument("--group", action="store_true", help="只验收群聊 CLI")
    scope.add_argument("--schedule", action="store_true", help="只验收定时任务 CLI")
    scope.add_argument("--schedule-handoff", action="store_true", help="验收定时会话、群聊与批次协作执行中的双向交接")
    scope.add_argument("--notify", action="store_true", help="只验收异步协作与汇总")
    scope.add_argument("--memory-bot", action="store_true", help="只验收记忆与 Bot")
    scope.add_argument("--session-file", action="store_true", help="只验收会话文件输入、回复截断和等待")
    options = parser.parse_args()
    if options.headless:
        cli = options.app.with_name("yi.exe" if os.name == "nt" else "yi").resolve(strict=True)
    else:
        from pywinauto import Application
        from smoke_desktop import release_background_sessions, run_isolated

        exe = options.app.resolve(strict=True)
        cli = exe.with_name("yi.exe" if os.name == "nt" else "yi").resolve(strict=True)
        run_isolated()
    with tempfile.TemporaryDirectory(prefix="yi-cli-smoke-") as directory:
        root = Path(directory).resolve()
        assert root.parent == Path(tempfile.gettempdir()).resolve()
        data = root / "数据"
        fixture = root / "fixture"
        project = root / "示例 项目"
        data.mkdir()
        fixture.mkdir()
        project.mkdir()
        settings = {
            "theme": "system", "accent": "violet", "font": "Microsoft YaHei UI", "size": 14,
            "general": {"language": "zh-CN"},
            "updates": {"channel": "local"},
            "providers": {"codex": False, "antigravity": True, "opencode": False, "codebuddy": False, "pi": False},
        }
        if (options.headless or options.handoff or options.watch or options.group or options.session_file
                or options.notify or options.schedule or options.schedule_handoff):
            settings["general"].update(desktop_notifications=False, notification_sound=False)
        if options.watch:
            settings["chat_defaults"] = {"default_full_access": False}
        (data / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        (project / "guide.md").write_text("# 验收\n", encoding="utf-8", newline="\n")
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("YI_CODE_")}
        env.update(YI_CODE_DATA_DIR=str(data), YI_CODE_ACP_FIXTURE=str(fixture),
                   GIT_CONFIG_GLOBAL=str(root / "gitconfig"), GIT_CONFIG_NOSYSTEM="1")
        def git(*args):
            subprocess.run(["git", "-C", project, *args], env=env, check=True, capture_output=True,
                           creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0, timeout=10)
        if not (options.handoff or options.watch or options.group or options.memory_bot
                or options.session_file or options.notify or options.schedule or options.schedule_handoff):
            git("init", "-b", "main")
            git("config", "user.name", "yi-cli smoke")
            git("config", "user.email", "yi-cli@example.invalid")
            git("add", "guide.md")
            git("commit", "-m", "test: seed isolated CLI project")
        app = handle = None

        def run(*args, sender=None, cwd=root, stdin=None):
            child_env = env.copy()
            if sender:
                child_env["YI_CODE_SESSION_ID"] = sender
            process = subprocess.run([cli, "--json", *args], cwd=cwd, env=child_env, input=stdin, capture_output=True,
                                     encoding="utf-8", timeout=12, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
            return process.returncode, json.loads(process.stdout) if process.stdout else {"error": process.stderr}

        def yi(*args, **kwargs):
            code, body = run(*args, **kwargs)
            assert code == 0 and body["ok"], (args, body)
            return body["result"]

        def history(session):
            trace = fixture / (session + ".jsonl")
            return [json.loads(line) for line in trace.read_text(encoding="utf-8").splitlines()] if trace.exists() else []

        def prompt_texts(session):
            return [event["request"]["params"]["prompt"][0]["text"] for event in history(session)
                    if event.get("request", {}).get("method") == "session/prompt"]

        def start_app(*args):
            with (root / "app.log").open("ab") as log:
                # 会话 Worker 可能比桌面存活更久，避免它继承并锁定临时目录。
                return subprocess.Popen([exe, *args], cwd=exe.parent, env=env, stdout=log, stderr=log)

        def open_app(*, enabled=("antigravity",)):
            nonlocal app, handle
            app = start_app()
            client = Application(backend="uia").connect(process=app.pid, timeout=10)
            window = client.window(title="yi-code · 本地开发工作台")
            window.wait("exists enabled", timeout=12)
            handle = window.handle
            wait_for(lambda: (result := run("status"))[0] == 0 and result[1]["result"]["busy"] is False
                     and result[1]["result"]["background"] is False, "桌面 CLI 未就绪")
            assert {item["agent"] for item in yi("catalog")["providers"] if item["enabled"]} == set(enabled)
            return window

        def close_app():
            nonlocal app, handle
            if app is not None:
                try:
                    MCP_SMOKE.stop_app(app, handle, root / "app.log")
                finally:
                    app = handle = None

        def restart_app(after_close=None, *, enabled=("antigravity",)):
            close_app()
            try:
                if after_close:
                    after_close()
            finally:
                open_app(enabled=enabled)
            return handle

        if options.headless:
            (fixture / "bot-defaults").touch()
            with MCP_SMOKE.engine_host(cli, root, env):
                assert yi("status")["background"] is True
                check_engine_management(project, data, run, yi)
                check_headless_config(run, yi, history)
                check_notifications(data, fixture, run, yi, prompt_texts)
                check_schedule(yi, prompt_texts, data)
                check_busy_schedule(yi, fixture, history, prompt_texts)
                assert yi("status")["background"] is True
            print("CLI 无窗口验收通过。", flush=True)
            return

        try:
            if options.watch:
                with MCP_SMOKE.engine_host(cli, root, env, handoff=True) as engine:
                    check_watch_workspaces(root, yi, start_app)
                    check_watch_main_chat_actions(root, yi, history, cli, env, start_app)
                    check_watch_main_chat(fixture, yi, history, prompt_texts, cli, env, start_app, engine)
                    check_watch(fixture, run, yi, prompt_texts, cli, env, start_app)
                    check_watch_inputs(root, run, yi, history, cli, env, start_app)
                    check_watch_queue(root, run, yi, prompt_texts, cli, env, start_app, headless=True)
                    check_watch_archive(root, run, yi, cli, env, start_app, headless=True)
                    assert engine.poll() is None, ("yi serve 提前退出", engine.returncode)
                    check_watch_main_chat_config(fixture, yi, cli, env, start_app, open_app)
                check_watch(fixture, run, yi, prompt_texts, cli, env)
                check_watch_inputs(root, run, yi, history, cli, env)
                check_watch_queue(root, run, yi, prompt_texts, cli, env, start_app, headless=False)
                check_watch_archive(root, run, yi, cli, env, start_app, headless=False)
                return
            if options.handoff:
                check_handoff(project, data, fixture, run, yi, history, prompt_texts,
                              open_app, close_app, cli, env)
                return
            open_app()
            if options.schedule_handoff:
                check_schedule_handoff(fixture, yi, history, prompt_texts, open_app, close_app, cli, env)
                return
            if options.schedule:
                check_schedule(yi, prompt_texts, data, restart_app)
                return
            if options.notify:
                check_notifications(data, fixture, run, yi, prompt_texts, restart_app)
                return
            if options.group:
                check_group(project, data, fixture, run, yi, history, restart_app)
                return
            if options.session_file:
                check_session_file(root, fixture, run, yi, history)
                return
            if options.memory_bot:
                check_memory_bot(root, data, run, yi, history, restart_app)
                return
            yi("project", "add", str(project))
            workspace = yi("workspace", "create", str(project), "--name", "审查")["id"]
            assert yi("file", "read", workspace, "guide.md")["text"] == "# 验收\n"
            (project / "guide.md").write_text("# 验收改动\n", encoding="utf-8", newline="\n")
            assert yi("git", "status", workspace)["changes"][0]["path"] == "guide.md"
            assert "+# 验收改动" in yi("git", "diff", workspace, "guide.md", "--area", "working")["diff"]
            yi("git", "stage", workspace, "guide.md")
            review = yi("git", "review", workspace)
            assert run("git", "commit", workspace, "--message", "wrong", "--reviewed", "wrong")[0] != 0
            assert yi("git", "commit", workspace, "--message", "test: CLI", "--reviewed", review["reviewed"])["commit"]
            assert not yi("git", "status", workspace)["changes"]
            assert yi("settings", "set", "compact_mode", "true")["general"]["compact_mode"]
            source = yi("session", "new", workspace, "--agent", "antigravity", "--name", "发件人",
                        "--standalone", "--activate")["session_id"]
            permissions = ("settings", "set", "default_full_access")
            assert not yi(*permissions, "false")["chat_defaults"]["default_full_access"]
            assert run(*permissions, "true", sender=source)[0] != 0
            assert not yi("settings", "get")["chat_defaults"]["default_full_access"]
            first = yi("session", "new", workspace, "--agent", "antigravity", "--name", "接收人", "--text", "队列等待")
            target = first["session_id"]
            assert first["workspace_id"] == workspace and first["state"] == "queued"
            first_wait_args = ("session", "wait", target, first["message_id"])
            assert yi(*first_wait_args, "--timeout", "0")["state"] in ("queued", "running")
            assert source != target and yi("status")["session_id"] == source
            try:
                wait_for(lambda: prompt_texts(target) == ["队列等待"], "first prompt")
            except AssertionError:
                print(yi("session", "show", target), history(target), yi("session", "queue", target))
                raise
            assert any(event.get("cli_injected") and event["workspace"] == workspace for event in history(target))
            receipt = yi("session", "send", target, "--text", "会话交接验收", sender=source)
            assert receipt["state"] == "queued"
            assert yi("session", "queue", target)[0]["id"] == receipt["message_id"]
            wait_args = ("session", "wait", target, receipt["message_id"])
            assert yi(*wait_args, "--timeout", "0")["state"] == "queued"
            timed_out = yi(*wait_args, "--timeout", "1")
            assert timed_out["state"] == "queued" and timed_out["timed_out"]
            assert run("session", "wait", source, receipt["message_id"], "--timeout", "0")[0] != 0
            restart_app()
            wait_for(lambda: yi("session", "show", target)["status"] == "running", "重启后没有接回后台任务")
            assert yi(*first_wait_args, "--timeout", "0")["state"] == "running"
            assert yi(*wait_args, "--timeout", "0")["state"] == "queued"
            assert prompt_texts(target) == ["队列等待"]
            assert len({event["pid"] for event in history(target)}) == 1
            print("重启后接回后台会话、原始消息 ID 和队列通过。", flush=True)
            detached = yi("session", "new", workspace, "--agent", "antigravity", "--text", "合成流式回复")
            detached_id = detached["session_id"]
            wait_for(lambda: prompt_texts(detached_id) == ["合成流式回复"], "等待后台流式任务")
            extra_session = None

            def finish_without_window():
                nonlocal extra_session
                with ThreadPoolExecutor(max_workers=3) as worker:
                    states = list(worker.map(lambda _: yi(*first_wait_args, "--timeout", "0")["state"], range(3)))
                    assert states == ["running"] * 3, states
                assert yi("status")["background"]
                assert yi(*wait_args, "--timeout", "0")["state"] == "queued"
                extra = yi("session", "send", target, "--text", "关窗队列验收")
                assert yi("session", "queue", target)[-1]["id"] == extra["message_id"]
                yi("session", "dequeue", target, extra["message_id"])
                (fixture / "continue-stream").touch()
                wait_for(lambda: any(event.get("finished") == "合成流式回复" for event in history(detached_id)),
                         "关窗后模拟端未完成回复")
                assert yi("session", "wait", detached_id, detached["message_id"], "--timeout", "8")["state"] == "completed"
                assert yi("session", "read", detached_id)[-1]["text"].endswith("合成流式回复")
                extra_session = yi("session", "new", workspace, "--agent", "antigravity", "--text", "关窗创建并发送")
                result = yi("session", "wait", extra_session["session_id"], extra_session["message_id"], "--timeout", "8")
                assert result["state"] == "completed" and "关窗创建并发送" in result["replies"][-1]
                cancelled = yi("session", "send", extra_session["session_id"], "--text", "取消等待回复")
                wait_for(lambda: len(prompt_texts(extra_session["session_id"])) == 2, "未收到后台任务")
                yi("session", "cancel", extra_session["session_id"])
                assert yi("session", "wait", extra_session["session_id"], cancelled["message_id"], "--timeout", "8")["state"] == "cancelled"

            restart_app(finish_without_window)
            assert not yi("status")["background"]
            assert yi("session", "wait", extra_session["session_id"], extra_session["message_id"], "--timeout", "0")["state"] == "completed"
            assert prompt_texts(extra_session["session_id"]) == ["关窗创建并发送", "取消等待回复"]
            wait_for(lambda: yi("session", "show", detached_id)["status"] == "unread", "关窗完成的回复未接回")
            result = yi("session", "wait", detached_id, detached["message_id"], "--timeout", "0")
            assert result["state"] == "completed" and result["replies"] == ["流式前段 · ", "流式后段 · 合成流式回复"]
            assert prompt_texts(detached_id) == ["合成流式回复"] and len({e["pid"] for e in history(detached_id)}) == 1
            assert yi(*first_wait_args, "--timeout", "0")["state"] == "running"
            assert yi(*wait_args, "--timeout", "0")["state"] == "queued"
            print("连续重启、关窗期间完成、原始进程与消息回执通过。", flush=True)
            next_receipt = yi("session", "send", target, "--text", "第二次交接验收", sender=source)

            def session_ids():
                return {item["id"] for item in yi("session", "list", "--workspace", workspace, "--archived")}

            queues_file = data / "library" / "queued-messages.json"
            original_sessions = session_ids()
            original_queues = json.loads(queues_file.read_text(encoding="utf-8"))
            for model, expected_error in (("nonexistent", "可选值"), ("denied", "错误码 -32602")):
                previous_traces = {path.stem for path in fixture.glob("*.jsonl")}
                code, failure = run(
                    "session", "new", workspace, "--agent", "antigravity", "--model", model,
                    "--text", "配置失败时不可发送",
                )
                assert code != 0 and expected_error in failure["error"], failure
                assert session_ids() == original_sessions
                assert json.loads(queues_file.read_text(encoding="utf-8")) == original_queues
                assert yi("status")["session_id"] == source
                traces = {path.stem for path in fixture.glob("*.jsonl")}
                failed_session, = traces - previous_traces - original_sessions
                assert not prompt_texts(failed_session)
                attempted = [
                    event["request"]["params"]["value"] for event in history(failed_session)
                    if event.get("request", {}).get("method") == "session/set_config_option"
                ]
                assert attempted == ([model] if model == "denied" else [])

            with ThreadPoolExecutor(max_workers=1) as worker:
                waiting = worker.submit(yi, *wait_args, "--timeout", "8", sender=source)
                (fixture / "continue-queue").touch()
                handoff = waiting.result(timeout=10)
            assert handoff["state"] == "completed" and handoff["message_id"] == receipt["message_id"]
            first_reply = yi(*first_wait_args, "--timeout", "0")
            assert first_reply["state"] == "completed" and "队列等待" in "".join(first_reply["replies"])
            assert "会话交接验收" in "".join(handoff["replies"])
            assert all("队列等待" not in reply and "第二次交接验收" not in reply for reply in handoff["replies"])
            next_reply = yi("session", "wait", target, next_receipt["message_id"], "--timeout", "8")
            assert next_reply["state"] == "completed" and "第二次交接验收" in "".join(next_reply["replies"])
            assert yi(*wait_args, "--timeout", "0") == handoff
            assert len(prompt_texts(target)) == 3
            assert prompt_texts(target)[1] == f"来自 yi-code 会话「发件人」({source}) 的消息\n\n会话交接验收"
            wait_for(lambda: any("会话交接验收" in entry["text"] and entry["role"] == "assistant"
                                 for entry in yi("session", "read", target)), "handoff result")
            assert yi("status")["session_id"] == source

            def send_and_wait(text, state):
                sent = yi("session", "send", target, "--text", text)
                result = yi("session", "wait", target, sent["message_id"], "--timeout", "8")
                assert result["state"] == state, result
                return result

            assert send_and_wait("模拟错误", "failed")["error"]
            approval = send_and_wait("取消审批", "awaiting_approval")
            paused = yi("session", "send", target, "--text", "将移除的消息")
            yi("session", "dequeue", target, paused["message_id"])
            assert run("session", "wait", target, paused["message_id"], "--timeout", "0")[0] != 0
            yi("session", "cancel", target)
            assert yi("session", "wait", target, approval["message_id"], "--timeout", "8")["state"] == "cancelled"
            question = send_and_wait("取消表单", "awaiting_answer")
            yi("session", "cancel", target)
            assert yi("session", "wait", target, question["message_id"], "--timeout", "8")["state"] == "cancelled"

            original = yi("session", "send", target, "--text", "插话验收")
            wait_for(lambda: prompt_texts(target)[-1] == "插话验收", "original steer prompt")
            rejected = yi("session", "send", target, "--text", "拒绝这条插话")
            yi("session", "steer", target, rejected["message_id"])
            rejected_reply = yi("session", "wait", target, rejected["message_id"], "--timeout", "8")
            assert rejected_reply["state"] == "failed" and rejected_reply["steered"]
            steered = yi("session", "send", target, "--text", "插话后完成")
            yi("session", "steer", target, steered["message_id"])
            shared = yi("session", "wait", target, steered["message_id"], "--timeout", "8")
            assert shared["state"] == "completed" and shared["steered"] and "模拟收到插话" in "".join(shared["replies"])
            assert yi("session", "wait", target, original["message_id"], "--timeout", "0")["replies"] == shared["replies"]

            catalog = yi("catalog")
            assert any(item["id"] == workspace for item in catalog["workspaces"])
            agy_catalog = next(item for item in catalog["providers"] if item["agent"] == "antigravity")
            assert agy_catalog["cached"] and agy_catalog["config"][0]["key"] == "test-provider"
            agy_models = yi("provider", "models", "--agent", "antigravity")
            assert agy_models["cached"] and agy_models["config"][0]["key"] == "test-provider"

            configured = yi(
                "session", "new", workspace,
                "--agent", "antigravity",
                "--name", "一步配置",
                "--model", "deep",
                "--text", "一步到位验收",
            )
            assert configured["config"][0]["current"] == "deep"
            assert configured["message_id"] and configured["state"] in ("submitted", "queued")
            wait_for(lambda: prompt_texts(configured["session_id"]) == ["一步到位验收"], "configured prompt")
            methods = [event["request"]["method"] for event in history(configured["session_id"]) if "request" in event]
            assert methods.index("session/set_config_option") < methods.index("session/prompt"), methods
            wait_for(lambda: yi("session", "show", configured["session_id"])["status"] in ("ready", "unread"), "configured idle")
            updated = yi("session", "config", configured["session_id"], "--model", "fast")
            assert updated["accepted"] and updated["config"][0]["current"] == "fast"
            bad_code, bad_body = run("session", "config", configured["session_id"], "--model", "nonexistent")
            assert bad_code != 0 and "fast" in bad_body["error"] and "deep" in bad_body["error"]
            provider_sid = yi("session", "show", configured["session_id"])["provider_session_id"]
            assert provider_sid and yi("session", "show", provider_sid)["id"] == configured["session_id"]
            provider_send = yi("session", "send", provider_sid, "--text", "按运行时ID发送", sender=source)
            assert provider_send["session_id"] == configured["session_id"]
            wait_for(lambda: any("按运行时ID发送" in text for text in prompt_texts(configured["session_id"])), "provider id send")
            missing_code, missing_body = run("session", "show", "missing-session-id")
            assert missing_code != 0 and "provider_session_id" in missing_body["error"]

            defaults = yi("settings", "set", "default_models", json.dumps({"antigravity": "deep"}))
            assert defaults["chat_defaults"]["default_models"]["antigravity"] == "deep"
            for options, expected_model in (
                ((), "deep"),
                (("--wait",), "deep"),
                (("--wait", "--config", "test-provider=fast"), "fast"),
            ):
                created = yi(
                    "session", "new", workspace, "--agent", "antigravity", "--text", "默认模型验收", *options,
                )
                assert created["state"] in ("queued", "submitted")
                if options:
                    assert created["config"][0]["current"] == expected_model
                result = yi("session", "wait", created["session_id"], created["message_id"], "--timeout", "8")
                assert result["state"] == "completed", result
                prompt_models = [
                    event["prompt_model"] for event in history(created["session_id"]) if "prompt_model" in event
                ]
                assert prompt_models == [expected_model]

            bot = yi("bot", "save", "--name", "摘要", "--agent", "antigravity", "--text", "Bot 验收")["bot_id"]
            assert yi("bot", "show", bot)["name"] == "摘要"
            assert yi("catalog")["global_bot_count"] == len(yi("bot", "list")) == 1
            assert run("bot", "run", "missing-workspace", bot)[0] != 0
            run_id = yi("bot", "run", workspace, bot)["session_id"]
            wait_for(lambda: prompt_texts(run_id) == ["Bot 验收"], "Bot prompt")
            check_helper_archive(data, fixture, workspace, source, bot, yi, run, prompt_texts, restart_app)
            assert yi("session", "show", run_id)["status"] != "archived"
            assert yi("session", "show", target)["status"] != "archived"
            yi("bot", "delete", bot, "--confirm")
            assert yi("catalog")["global_bot_count"] == 0
            assert yi("session", "show", run_id)["id"] == run_id
            yi("terminal", "open", workspace)
            wait_for(lambda: yi("terminal", "read", workspace)["status"] == "running", "terminal ready")
            yi("terminal", "send", workspace, "--text", "Write-Output 'YI-CLI-SMOKE'", "--enter")
            wait_for(lambda: "YI-CLI-SMOKE" in [line.strip() for line in yi("terminal", "read", workspace)["screen"].splitlines()], "terminal output")
            yi("terminal", "close", workspace)
            assert run("workspace", "delete", workspace)[0] != 0
            print("CLI commands, Git review and commit, message-specific replies, ACP injection, Bot, terminal and settings passed.")
        finally:
            try:
                close_app()
            finally:
                release_background_sessions(data, root / "app.log")


if __name__ == "__main__":
    main()
