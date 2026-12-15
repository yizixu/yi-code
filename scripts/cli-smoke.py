"""用独立 Windows 桌面和临时数据目录验收模拟 ACP 版 CLI。"""

import argparse
import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import tempfile
import time

from pywinauto import Application
import win32api
import win32con
import win32gui
from smoke_desktop import run_isolated


ROOT = Path(__file__).resolve().parents[1]
RELEASE = ROOT / "target" / "release"
APP = RELEASE / "yi-code-acp-smoke.exe"


def wait_for(read, label):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(0.08)
    raise AssertionError(label)


def stop_app(app, handle, log):
    if handle and win32gui.IsWindow(handle):
        win32gui.PostMessage(handle, win32con.WM_CLOSE, 0, 0)
    try:
        code = app.wait(timeout=12)
    except subprocess.TimeoutExpired:
        app.terminate()
        app.wait(timeout=8)
        raise
    assert code == 0, ("工作台未正常退出", code, log.read_text(encoding="utf-8", errors="replace")[-8000:])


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


def check_memory_bot(root, data, run, yi, history, restart_app):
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
    source_b = yi("session", "new", workspace_b, "--agent", "antigravity", "--name", "乙会话", "--activate")["session_id"]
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

    bot_a = yi("bot", "save", "--name", "甲助手", "--agent", "antigravity", "--text", persona_a)["bot_id"]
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
    check_wire(session_a, next_prompt, [persona_a, global_note, project_a_note, bot_a_note, agent_note],
               [persona_b, project_b_note, bot_b_note], "重启后继续对话")
    print("工作台重启后记忆、变更历史、Bot 配置、会话历史和角色注入均通过。", flush=True)

    yi("memory", "delete", "--target", "global", "--index", "1")
    window = Application(backend="uia").connect(handle=handle).window(handle=handle)

    def invoke(title):
        control = window.child_window(title=title, control_type="Button", found_index=0)
        control.wait("exists enabled", timeout=8)
        control.invoke()

    def click_text(title):
        control = window.child_window(title=title, control_type="Text")
        control.wait("exists", timeout=8)
        center = control.rectangle().mid_point()
        position = win32api.MAKELONG(*win32gui.ScreenToClient(handle, (center.x, center.y)))
        win32gui.SendMessage(handle, win32con.WM_LBUTTONDOWN, win32con.MK_LBUTTON, position)
        win32gui.SendMessage(handle, win32con.WM_LBUTTONUP, 0, position)

    invoke("Bot 与记忆管理")
    click_text("跨项目共享 · 0 条")
    invoke("历史记录")
    invoke("恢复")
    wait_for(lambda: contents() == [global_note], "删除的记忆未恢复")
    restored = memory_history()[-1]
    assert (restored["action"], restored["after"], restored["source"]) == ("restore", global_note, "manual")
    restart_app()
    assert contents() == [global_note] and memory_history()[-1] == restored
    print("桌面恢复删除的记忆并在重启后保留正文和恢复历史。", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, default=APP, help="启用 acp-smoke 的程序")
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--memory-bot", action="store_true", help="只验收记忆与 Bot")
    scope.add_argument("--session-file", action="store_true", help="只验收会话文件输入、回复截断和等待")
    options = parser.parse_args()
    exe = options.app.resolve(strict=True)
    cli = exe.with_name("yi.exe").resolve(strict=True)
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
            "updates": {"channel": "local"},
            "providers": {"codex": False, "antigravity": True, "opencode": False, "codebuddy": False},
        }
        if options.session_file:
            settings["general"] = {"desktop_notifications": False, "notification_sound": False}
        (data / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        (project / "guide.md").write_text("# 验收\n", encoding="utf-8", newline="\n")
        env = {key: value for key, value in os.environ.items() if not key.startswith("YI_CODE_")}
        env.update(YI_CODE_DATA_DIR=str(data), YI_CODE_ACP_FIXTURE=str(fixture),
                   GIT_CONFIG_GLOBAL=str(root / "gitconfig"), GIT_CONFIG_NOSYSTEM="1")
        def git(*args):
            subprocess.run(["git.exe", "-C", project, *args], env=env, check=True, capture_output=True,
                           creationflags=subprocess.CREATE_NO_WINDOW, timeout=10)
        if not (options.memory_bot or options.session_file):
            git("init", "-b", "main")
            git("config", "user.name", "yi-cli smoke")
            git("config", "user.email", "yi-cli@example.invalid")
            git("add", "guide.md")
            git("commit", "-m", "test: seed isolated CLI project")
        app = handle = None

        def run(*args, sender=None, cwd=None):
            child_env = env.copy()
            if sender:
                child_env["YI_CODE_SESSION_ID"] = sender
            process = subprocess.run([cli, "--json", *args], cwd=cwd, env=child_env, capture_output=True,
                                     encoding="utf-8", timeout=12, creationflags=subprocess.CREATE_NO_WINDOW)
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

        def open_app():
            nonlocal app, handle
            with (root / "app.log").open("ab") as log:
                app = subprocess.Popen([exe], cwd=root, env=env, stdout=log, stderr=log)
            client = Application(backend="uia").connect(process=app.pid, timeout=10)
            window = client.window(title="yi-code · 本地开发工作台")
            window.wait("exists enabled", timeout=12)
            handle = window.handle
            wait_for(lambda: (result := run("status"))[0] == 0 and not result[1]["result"]["busy"], "CLI 未就绪")
            assert [item["agent"] for item in yi("catalog")["providers"] if item["enabled"]] == ["antigravity"]

        def restart_app():
            nonlocal app, handle
            previous, app = app, None
            stop_app(previous, handle, root / "app.log")
            handle = None
            open_app()
            return handle

        try:
            open_app()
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
            source = yi("session", "new", workspace, "--agent", "antigravity", "--name", "发件人", "--activate")["session_id"]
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
            if app:
                stop_app(app, handle, root / "app.log")


if __name__ == "__main__":
    run_isolated()
    main()
