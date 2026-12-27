"""用临时数据目录和模拟 ACP 验收 yi.exe MCP 的桌面或无窗口宿主。"""

import argparse
from contextlib import contextmanager, suppress
import json
import os
from pathlib import Path
from queue import Empty, Queue
import subprocess
import tempfile
from threading import Thread
import time
from uuid import UUID


ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "target" / "release" / "yi-code-acp-smoke.exe"
VERSION = "2025-06-18"
MISSING_ID = "00000000-0000-0000-0000-000000000000"
TOOLS = {
    "yi_catalog": ("", ""),
    "yi_status": ("", ""),
    "yi_session_list": ("", "workspace archived side_chat parent since"),
    "yi_session_create": ("agent", "workspace name text model effort speed standalone notify batch allow_delegation"),
    "yi_session_send": ("id text", "notify batch"),
    "yi_session_batch_close": ("batch", ""),
    "yi_session_read": ("id", "limit since search"),
    "yi_session_wait": ("id message_id", "timeout"),
    "yi_bot_list": ("", ""),
    "yi_bot_run": ("id", "workspace notify batch allow_delegation"),
    "yi_group_list": ("", "workspace"),
    "yi_group_create": ("name", "workspace agent bot member host model effort speed"),
    "yi_group_add": ("group_id", "agent bot member host model effort speed"),
    "yi_group_show": ("group_id", ""),
    "yi_group_read": ("group_id", "limit"),
    "yi_group_send": ("group_id text", "to all"),
    "yi_memory_search": ("target", "query"),
    "yi_memory_write": ("target text", "index"),
    "yi_provider_models": ("", "agent"),
    "yi_schedule_list": ("", "enabled"),
    "yi_schedule_show": ("id", "limit"),
    "yi_schedule_save": ("", "id name enabled once every daily weekly cron agent workspace bot session group model reuse_session text catch_up"),
    "yi_schedule_toggle": ("id enabled", ""),
    "yi_schedule_run": ("id", ""),
    "yi_schedule_delete": ("id", ""),
    "yi_skill_list": ("", ""),
    "yi_skill_read": ("name", ""),
}


def wait_for(read, label):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if value := read():
            return value
        time.sleep(0.08)
    raise AssertionError(label)


class Mcp:
    def __init__(self, process, stderr_path):
        self.process = process
        self.stderr_path = stderr_path
        self.inbox = Queue()
        self.next_id = 1
        self.reader = Thread(target=self.read_stdout, daemon=True)
        self.reader.start()

    def read_stdout(self):
        try:
            for line in self.process.stdout:
                self.inbox.put(line)
        finally:
            self.inbox.put(None)

    def write(self, **fields):
        frame = json.dumps({"jsonrpc": "2.0", **fields}, ensure_ascii=False)
        self.process.stdin.write(frame.encode("utf-8") + b"\n")
        self.process.stdin.flush()

    def request(self, method, params):
        request_id = self.next_id
        self.next_id += 1
        self.write(id=request_id, method=method, params=params)
        deadline = time.monotonic() + 25
        while True:
            try:
                line = self.inbox.get(timeout=max(0, deadline - time.monotonic()))
            except Empty:
                line = None
            assert line and line.endswith(b"\n"), (method, line, self.process.poll(), log_tail(self.stderr_path))
            response = json.loads(line.decode("utf-8"))
            assert response["jsonrpc"] == "2.0", response
            if "id" not in response and response.get("method", "").startswith("notifications/"):
                continue
            assert type(response.get("id")) is int and response["id"] == request_id, (method, response)
            assert ("result" in response) != ("error" in response), response
            return response

    def initialize(self):
        response = self.request("initialize", {
            "protocolVersion": VERSION,
            "capabilities": {},
            "clientInfo": {"name": "yi-mcp-smoke", "version": "1"},
        })
        result = response.get("result")
        assert result and result["protocolVersion"] == VERSION, response
        assert isinstance(result["capabilities"]["tools"], dict) and result["serverInfo"]["name"], result
        self.write(method="notifications/initialized")

    def check_tools(self):
        tools = []
        params = {}
        while True:
            response = self.request("tools/list", params)
            assert "result" in response, response
            result = response["result"]
            tools.extend(result["tools"])
            if not (cursor := result.get("nextCursor")):
                break
            params = {"cursor": cursor}
            assert len(tools) < len(TOOLS), result
        assert sorted(tool["name"] for tool in tools) == sorted(TOOLS), tools
        for tool in tools:
            required, optional = (part.split() for part in TOOLS[tool["name"]])
            schema = tool["inputSchema"]
            assert schema["type"] == "object", tool
            assert set(schema.get("required", [])) == set(required), tool
            assert set(schema.get("properties", {})) == set(required + optional), tool

    def call(self, name, /, **arguments):
        response = self.request("tools/call", {"name": name, "arguments": arguments})
        result = response.get("result")
        assert isinstance(result, dict) and result.get("isError", False) is False, (name, response)
        content = result.get("structuredContent")
        assert isinstance(content, dict) and "ok" not in content, (name, response)
        return content

    def items(self, name, **arguments):
        result = self.call(name, **arguments)
        assert set(result) == {"items"} and isinstance(result["items"], list), (name, result)
        return result["items"]

    def rejected(self, name, /, *, reason=None, **arguments):
        response = self.request("tools/call", {"name": name, "arguments": arguments})
        if "error" in response:
            failure = response["error"]
            assert type(failure["code"]) is int and failure["message"], response
        else:
            failure = response["result"]
            assert failure.get("isError") is True and failure["content"], response
        if reason:
            assert reason in json.dumps(failure, ensure_ascii=False), (name, response)


def log_tail(path):
    return path.read_text(encoding="utf-8", errors="replace")[-8000:]


@contextmanager
def engine_host(cli, root, env, *, handoff=False):
    from smoke_desktop import release_background_sessions

    log_path = root / "app.log"
    with log_path.open("ab") as log:
        engine = subprocess.Popen([cli, "serve"], cwd=root, env=env, stdin=subprocess.DEVNULL,
                                  stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)

    def ready():
        assert engine.poll() is None, ("yi serve 提前退出", engine.returncode)
        probe = subprocess.run([cli, "--json", "workspace", "list"], cwd=root, env=env,
                               capture_output=True, encoding="utf-8", timeout=10,
                               creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
        if probe.returncode != 0:
            return False
        body = json.loads(probe.stdout)
        assert body["ok"] is True, body
        return any(row["scratch"] for row in body["result"])

    try:
        wait_for(ready, "yi serve CLI 未就绪")
        assert engine.poll() is None, ("yi serve 提前退出", engine.returncode)
        yield engine
        if handoff:
            code = engine.wait(timeout=8)
            assert code == 0, ("桌面接管时 yi serve 异常退出", code)
        else:
            assert engine.poll() is None, ("yi serve 提前退出", engine.returncode)
    except Exception:
        print(log_tail(log_path), flush=True)
        raise
    finally:
        if engine.poll() is None:
            engine.terminate()
        engine.wait(timeout=8)
        if not handoff:
            release_background_sessions(Path(env["YI_CODE_DATA_DIR"]), log_path)


def stop_app(app, handle, log_path):
    import win32con
    import win32gui

    if not handle:
        if app.poll() is None:
            app.terminate()
        app.wait(timeout=8)
        return
    if win32gui.IsWindow(handle):
        win32gui.PostMessage(handle, win32con.WM_CLOSE, 0, 0)
    try:
        code = app.wait(timeout=12)
    except subprocess.TimeoutExpired:
        app.kill()
        app.wait(timeout=8)
        raise
    assert code == 0, ("工作台未正常退出", code, log_tail(log_path))


@contextmanager
def desktop_host(app_path, root, env):
    from pywinauto import Application
    from smoke_desktop import release_background_sessions

    app_log = root / "app.log"
    handle = None
    with app_log.open("wb") as log:
        app = subprocess.Popen([app_path], cwd=root, env=env, stdout=log, stderr=log)
    try:
        window = Application(backend="uia").connect(process=app.pid, timeout=10).window(
            title="yi-code · 本地开发工作台")
        window.wait("exists enabled", timeout=12)
        handle = window.handle
        yield
    except Exception:
        print(log_tail(app_log), flush=True)
        raise
    finally:
        try:
            stop_app(app, handle, app_log)
        finally:
            release_background_sessions(root / "数据", app_log)


@contextmanager
def open_mcp(cli, root, env, workspace, session, server=None):
    mcp_env = {key: value for key, value in env.items() if not key.upper().startswith("YI_CODE_")}
    mcp_env.update(YI_CODE_CLI=str(cli), YI_CODE_DATA_DIR=env["YI_CODE_DATA_DIR"],
                   YI_CODE_WORKSPACE_ID=workspace, YI_CODE_SESSION_ID=session)
    args = [cli, "mcp"]
    if server:
        args = [server["command"], *server["args"]]
        mcp_env.update({pair["name"]: pair["value"] for pair in server["env"]})
    stderr_path = root / f"mcp-{session}.log"
    with stderr_path.open("wb") as stderr:
        process = subprocess.Popen(args, cwd=root, env=mcp_env,
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr,
                                   creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
        client = Mcp(process, stderr_path)
        try:
            client.initialize()
            yield client
        except Exception:
            if diagnostics := log_tail(stderr_path):
                print(diagnostics, flush=True)
            raise
        finally:
            with suppress(BrokenPipeError):
                process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
            client.reader.join(timeout=2)
            assert not client.reader.is_alive(), "MCP 读取线程未退出"
            process.stdout.close()
        assert process.returncode == 0, (process.returncode, log_tail(stderr_path))


def check_identity(mcp, yi, workspace, session, headless):
    status = mcp.call("yi_status")
    assert status["identity"] == {"workspace_id": workspace, "session_id": session}, status
    host = status["status"]
    current = yi("status")
    for key in ("workspace_id", "session_id", "group_id", "project"):
        assert host[key] == current[key], status
    assert host["background"] is current["background"] is headless and isinstance(host["busy"], bool), status


def check_bot_selection(yi, cli, root, env, workspace, fixture):
    source = root / "简报.md"
    source.write_text("---\nname: briefing\ndescription: 生成每日简报\n---\n先读今日待办。", encoding="utf-8")
    assert yi("skill", "install", source)["name"] == "briefing"
    exported = root / "导出.md"
    yi("skill", "export", "briefing", exported)
    assert exported.read_bytes() == source.read_bytes()
    bot = yi("bot", "save", "--name", "简报助手", "--agent", "antigravity", "--text", "生成简报",
             "--tools", "memory", "--skills", "briefing")["bot_id"]
    run = yi("bot", "run", workspace, bot)
    slug = run["session_id"]
    assert yi("session", "wait", slug, run["message_id"], "--timeout", "10")["state"] == "completed"
    trace = [json.loads(line) for line in (fixture / f"{slug}.jsonl").read_text(encoding="utf-8").splitlines()]
    server, = next(event["request"]["params"]["mcpServers"] for event in trace
                   if event.get("request", {}).get("method") == "session/new")
    server_env = {pair["name"]: pair["value"] for pair in server["env"]}
    assert Path(server_env["YI_CODE_CLI"]).resolve() == cli, server
    with open_mcp(cli, root, env, workspace, slug, server) as mcp:
        tools = mcp.request("tools/list", {})["result"]["tools"]
        assert {tool["name"] for tool in tools} == {"yi_skill_list", "yi_skill_read", "yi_memory_search", "yi_memory_write"}
        mcp.rejected("yi_session_list")
        mcp.rejected("yi_skill_read", name="yi-code")
        assert mcp.call("yi_memory_search", target="self")["entries"] == []
        assert mcp.items("yi_skill_list")[0]["name"] == "briefing"
        resource, = mcp.request("resources/list", {})["result"]["resources"]
        manifest, = mcp.request("skills/list", {})["result"]["skills"]
        assert manifest["uri"] == resource["uri"] and manifest["frontmatter"]["name"] == "briefing"
        assert mcp.request("skills/get", {"uri": resource["uri"]})["result"]["skill"] == manifest
        assert "error" in mcp.request("skills/get", {"uri": "skill://yi-code/SKILL.md"})
        doc = mcp.request("resources/read", {"uri": resource["uri"]})["result"]["contents"][0]
        assert doc["text"] == source.read_bytes().decode("utf-8"), doc
        assert "error" in mcp.request("resources/read", {"uri": "skill://yi-code/SKILL.md"})
    assert yi("skill", "remove", "briefing")["removed"] == "briefing"
    print("托管 MCP 后台进程、Bot 工具组和技能筛选、技能安装导出卸载通过。", flush=True)


def check_sessions(mcp, yi, fixture, workspace, source, scratch, bot, bot_text):
    def reply(receipt, timeout=8):
        result = mcp.call("yi_session_wait", id=receipt["session_id"],
                          message_id=receipt["message_id"], timeout=timeout)
        assert result["session_id"] == receipt["session_id"], result
        assert result["message_id"] == receipt["message_id"], result
        return result

    rows = mcp.items("yi_session_list", workspace=workspace, archived=False, side_chat=False)
    assert any(row["id"] == source and row["workspace_id"] == workspace for row in rows), rows
    assert source not in {row["id"] for row in mcp.items("yi_session_list", workspace=scratch)}
    side_chats = mcp.items("yi_session_list", workspace=workspace, side_chat=True)
    assert source in {row["id"] for row in side_chats} and all(row["side_chat"] for row in side_chats), side_chats
    mcp.rejected("yi_session_send", id=source)
    mcp.rejected("yi_session_read", id=source, limit="1")
    mcp.rejected("yi_session_send", id=source, text="禁止自发自收", reason="另一个会话")
    mcp.rejected("yi_session_read", id="missing-session", reason="找不到指定会话")
    mcp.rejected("yi_session_create", agent="codex", reason="供应商当前不可用")
    mcp.rejected("yi_session_create", agent="antigravity", permission="full-access")
    assert {row["id"] for row in mcp.items("yi_session_list", workspace=workspace)} == {row["id"] for row in rows}

    first_text = "队列等待"
    second_text = "MCP 会话交接 · 中文 🌏\n第二行"
    gate = fixture / "continue-queue"
    try:
        created = mcp.call("yi_session_create", agent="antigravity", name="MCP 协助会话",
                           text=first_text, model="deep", effort="high", speed="priority")
        target = created["session_id"]
        assert target != source and created["workspace_id"] == workspace, created
        assert created["helper_for"] == source and created["side_chat"], created
        assert created["state"] in ("queued", "submitted"), created
        assert {slot["key"]: slot["current"] for slot in created["config"]} == {
            "test-provider": "deep", "thought_level": "high", "speed": "priority", "mode": "ask",
        }, created
        UUID(created["message_id"])
        wait_for(lambda: reply(created, timeout=0)["state"] == "running", "MCP 首条消息未进入运行状态")
        sent = mcp.call("yi_session_send", id=target, text=second_text)
        assert sent["session_id"] == target and sent["message_id"] != created["message_id"], sent
        assert sent["state"] == "queued", sent
        row, = mcp.items("yi_session_list", workspace=workspace, parent=source, side_chat=True)
        assert row["id"] == target and row["queue_count"] == 1 and not row["has_draft"], row
        assert row["pending_approvals"] == row["pending_questions"] == 0, row
        assert not mcp.items("yi_session_list", parent=source[:-1])
        assert not mcp.items("yi_session_list", parent=source, workspace=scratch)
        UUID(sent["message_id"])
        pending = reply(sent, timeout=0)
        assert pending["state"] == "queued" and not pending.get("timed_out"), pending
        expired = reply(sent, timeout=1)
        assert expired["state"] == "queued" and expired["timed_out"] is True, expired
        mcp.rejected("yi_session_wait", id=target, message_id=MISSING_ID, timeout=0, reason="找不到消息")
    finally:
        gate.touch()

    first = reply(created)
    assert first["state"] == "completed" and first["replies"][-1] == "流式后段 · " + first_text, first
    second = reply(sent)
    forwarded = f"来自 yi-code 会话「MCP 发件人」({source}) 的消息\n\n{second_text}"
    assert second["state"] == "completed" and second["replies"][-1] == "流式后段 · " + forwarded, second
    assert reply(sent, timeout=0) == second
    archived = wait_for(lambda: next((row for row in mcp.items("yi_session_list", workspace=workspace, archived=True, side_chat=True, parent=source)
                                      if row["id"] == target and row["status"] == "archived"), None),
                        "协助会话未归档")
    assert archived["helper_for"] == source and archived["provider_session_id"], archived
    assert archived["queue_count"] == 0 and not archived["has_draft"], archived
    assert archived.get("updated_at"), archived
    assert target not in {row["id"] for row in mcp.items("yi_session_list", workspace=workspace)}
    recent_archived = mcp.items("yi_session_list", workspace=workspace, archived=True, since="1d")
    assert any(row["id"] == target for row in recent_archived), recent_archived
    assert not mcp.items("yi_session_list", workspace=workspace, archived=True, since="2099-01-01")
    mcp.rejected("yi_session_list", since="not-a-time", reason="无法解析 since")
    message, = mcp.items("yi_session_read", id=target, limit=1, since="1d")
    assert message["role"] == "assistant" and message["text"].endswith(forwarded), message
    assert message.get("timestamp"), message
    assert mcp.items("yi_session_read", id=target, search=forwarded, limit=1) == [message]
    assert not mcp.items("yi_session_read", id=target, search="不存在的归档内容")
    assert not mcp.items("yi_session_read", id=target, since="2099-01-01")

    trace = [json.loads(line) for line in (fixture / f"{target}.jsonl").read_text(encoding="utf-8").splitlines()]
    wire_prompts = [event["request"]["params"]["prompt"][0]["text"] for event in trace
                    if event.get("request", {}).get("method") == "session/prompt"]
    assert wire_prompts == [first_text, forwarded], wire_prompts
    model_frames = [event for event in trace if "prompt_model" in event]
    assert model_frames and all((event["prompt_model"], event["thought_level"], event["speed"], event["mode"])
                                == ("deep", "high", "priority", "ask") for event in model_frames), model_frames
    models = mcp.call("yi_provider_models", agent="antigravity")
    assert models["agent"] == "antigravity" and models["available"] and models["cached"], models
    assert any(option["key"] == "test-provider" for option in models["config"]), models
    assert [row["agent"] for row in mcp.items("yi_provider_models") if row["enabled"]] == ["antigravity"]

    failed = reply(mcp.call("yi_session_create", workspace=workspace, agent="antigravity", text="模拟错误"))
    assert failed["state"] == "failed" and "错误码 -32603" in failed["error"], failed
    assert "不得显示的模拟敏感错误载荷" not in failed["error"], failed

    approval = mcp.call("yi_session_create", agent="antigravity", text="取消审批")
    try:
        assert approval["helper_for"] == source and approval["side_chat"], approval
        pending = reply(approval)
        assert pending["state"] == "awaiting_approval", pending
        row = next(item for item in mcp.items("yi_session_list", parent=source) if item["id"] == approval["session_id"])
        assert row["pending_approvals"] == 1 and row["pending_questions"] == 0, row
        mcp.rejected("yi_session_approve", id=approval["session_id"])
        assert reply(approval, timeout=0)["state"] == "awaiting_approval"
    finally:
        yi("session", "cancel", approval["session_id"])
    assert reply(approval)["state"] == "cancelled"
    print("会话创建、发送、等待、归档读取、供应商配置和审批权限通过。", flush=True)

    def notifications():
        trace = (fixture / f"{source}.jsonl").read_text(encoding="utf-8").splitlines()
        requests = [json.loads(line).get("request", {}) for line in trace]
        prompts = [r["params"]["prompt"][0]["text"] for r in requests if r.get("method") == "session/prompt"]
        return [json.loads(text.splitlines()[-1]) for text in prompts if text.startswith("[yi-code 异步协作结果]")]

    assert not notifications() and not created["notify_registered"] and not sent["notify_registered"]
    mcp.rejected("yi_session_create", agent="antigravity", notify=True, reason="首条任务")
    independent = yi("session", "new", workspace, "--agent", "antigravity", "--wait")["session_id"]
    solo = mcp.call("yi_session_send", id=independent, text="独立回传", notify=True)
    assert solo["notify_registered"]
    wait_for(lambda: len(notifications()) == 1, "MCP 独立回传未唤醒")
    assert notifications()[0]["tasks"][0]["message_id"] == solo["message_id"]
    wait_for(lambda: yi("session", "show", source)["status"] in ("ready", "unread"), "回传未结束")
    fast = mcp.call("yi_session_create", agent="antigravity", model="deep", text="快速任务", batch="MCP 验收")
    assert reply(fast)["state"] == "completed" and len(notifications()) == 1
    bot_job = mcp.call("yi_bot_run", id=bot, batch="MCP 验收")
    another = mcp.call("yi_session_send", id=independent, text="另一个任务", batch="MCP 验收")
    jobs = [fast, bot_job, another]
    assert len(notifications()) == 1, "收批前已收到批次通知"
    closed = mcp.call("yi_session_batch_close", batch="MCP 验收")
    assert closed["closed"] and closed["task_count"] == len(jobs), closed
    assert all(job["notify_registered"] and job["notification_id"] == closed["notification_id"] for job in jobs), jobs
    wait_for(lambda: len(notifications()) == 2, "MCP 批次未唤醒")
    wait_for(lambda: yi("session", "show", source)["status"] in ("ready", "unread"), "批次汇总未结束")
    _, event = notifications()
    assert event["event_id"] == closed["notification_id"] and event["source_session_id"] == source, event
    assert event["batch"] == "MCP 验收" and event["event"] == "yi.session.result", event
    assert [(task["session_id"], task["message_id"], task["state"]) for task in event["tasks"]] == [
        (job["session_id"], job["message_id"], "completed") for job in jobs
    ], event
    mcp.rejected("yi_session_batch_close", batch="MCP 验收")
    for job, text in ((fast, "快速任务"), (bot_job, bot_text)):
        slug = job["session_id"]
        assert job["helper_for"] == source and job["side_chat"], job
        wait_for(lambda: yi("session", "show", slug)["status"] == "archived", f"批次助手未归档 {slug}")
        saved = reply(job, timeout=0)
        assert saved["state"] == "completed" and saved["replies"][-1] == "流式后段 · " + text, saved
        last, = mcp.items("yi_session_read", id=slug, limit=1)
        assert last["role"] == "assistant" and last["text"].endswith(text), last
    assert len(notifications()) == 2
    print("MCP 单条通知、普通助手与 Bot 和已有会话混合收批、单次汇总和归档回读通过。", flush=True)


def check_schedule(mcp, workspace):
    task = mcp.call("yi_schedule_save", name="MCP 定时巡检", every=60, agent="antigravity", text="检查进度")
    task_id = task["id"]
    assert task["target"]["workspace_id"] == workspace, task
    assert not mcp.call("yi_schedule_toggle", id=task_id, enabled=False)["enabled"]
    assert not mcp.items("yi_schedule_list", enabled=True)
    receipt = mcp.call("yi_schedule_run", id=task_id)
    record, = wait_for(lambda: mcp.call("yi_schedule_show", id=task_id)["runs"], "MCP 定时任务未分发")
    assert record["id"] == receipt["run_id"] and record["status"] == "launched", record
    result = mcp.call("yi_session_wait", id=record["session_id"], message_id=record["message_id"], timeout=8)
    assert result["state"] == "completed" and "检查进度" in result["replies"][-1], result
    assert mcp.call("yi_schedule_delete", id=task_id)["deleted"]
    assert not mcp.items("yi_schedule_list")
    print("MCP 定时任务沿用托管会话工作区，暂停、手动执行、结果和删除通过。", flush=True)


def check_memory_bot(mcp, workspace, bot, bot_text, source):
    assert mcp.call("yi_memory_search", target="global")["entries"] == []
    mcp.rejected("yi_memory_search", target="self", reason="不是 Bot 会话")
    note = "MCP 记忆增查 · 中文 🌏"
    entry = mcp.call("yi_memory_write", target="global", text=note)["entry"]
    assert entry["index"] == 1 and entry["content"] == note, entry
    new_note = note + " 已更新"
    updated = mcp.call("yi_memory_write", target="global", index=entry["index"], text=new_note)["entry"]
    assert updated["index"] == entry["index"] and updated["content"] == new_note, updated
    assert mcp.call("yi_memory_search", target="global", query="已更新")["entries"] == [updated]
    assert mcp.call("yi_memory_search", target="global", query="无匹配的验收字符串")["entries"] == []
    mcp.rejected("yi_memory_write", target="global", index=99, text="无效序号")
    assert mcp.call("yi_memory_search", target="global")["entries"] == [updated]

    item, = mcp.items("yi_bot_list")
    assert item["id"] == bot and item["name"] == "MCP 模拟 Bot", item
    assert "prompt" not in item and bot_text not in json.dumps(item, ensure_ascii=False), item
    mcp.rejected("yi_bot_run", id=MISSING_ID, workspace=workspace, reason="找不到指定 Bot")
    launched = mcp.call("yi_bot_run", id=bot, notify=True)
    assert launched["notify_registered"] and launched["notification_id"], launched
    assert launched["helper_for"] == source and launched["side_chat"], launched
    assert launched["workspace_id"] == workspace and launched["scope"] == "global", launched
    reply = mcp.call("yi_session_wait", id=launched["session_id"], message_id=launched["message_id"], timeout=8)
    assert reply["state"] == "completed" and reply["replies"][-1] == "流式后段 · " + bot_text, reply
    print("记忆新增、更新、搜索和 Bot 运行通过。", flush=True)


def check_group(mcp, yi, fixture, workspace, scratch, group_id, first, second, other_group):
    summary, = mcp.items("yi_group_list", workspace=workspace)
    assert summary["group_id"] == group_id and summary["workspace_id"] == workspace, summary
    assert summary["member_count"] == 2 and mcp.items("yi_group_list", workspace=scratch) == []
    shown = mcp.call("yi_group_show", group_id=group_id)
    assert {key: shown[key] for key in summary} == summary, shown
    assert {member["slug"]: member["name"] for member in shown["members"]} == {first: "甲", second: "乙"}, shown
    assert mcp.items("yi_group_read", group_id=group_id) == []
    for tool in ("yi_group_show", "yi_group_read"):
        mcp.rejected(tool, group_id=other_group, reason="只能访问自己所在的群聊")
    mcp.rejected("yi_group_send", group_id=other_group, text="跨群发送", reason="只能访问自己所在的群聊")
    mcp.rejected("yi_group_create", name="群成员建群", agent="antigravity", reason="群成员会话")
    mcp.rejected("yi_group_add", group_id=group_id, agent="antigravity", reason="群成员会话")
    mcp.rejected("yi_group_send", group_id=group_id, to=second, text="成员空闲时发送", reason="当前群聊轮次内")
    mcp.rejected("yi_session_read", id=second, reason="群成员会话请通过 group 命令访问")
    mcp.rejected("yi_session_send", id=second, text="绕过群聊发送", reason="群成员会话请通过 group 命令访问")
    assert not {first, second}.intersection(row["id"] for row in mcp.items("yi_session_list", workspace=workspace))
    assert mcp.items("yi_group_read", group_id=group_id) == []

    gate = fixture / "continue-compact"
    try:
        parent = yi("group", "send", group_id, "--to", first, "--text", "紧凑模式验收")["round_id"]
        wait_for(lambda: any(row["id"] == parent and row["replies"][0]["state"] == "running"
                             for row in mcp.items("yi_group_read", group_id=group_id)), "群聊轮次未运行")
        mcp.rejected("yi_group_send", group_id=group_id, text="向自己派发", to=first, reason="不能点名自己")
        text = "MCP 点名转交 · 中文 🌏"
        sent = mcp.call("yi_group_send", group_id=group_id, text=text, to=second)
        assert sent["group_id"] == group_id and sent["members"] == [second], sent
        assert sent["round_id"] != parent, sent
        UUID(sent["round_id"])
        mcp.rejected("yi_group_send", group_id=group_id, text="重复派发", to=second, reason="本轮已点名")
        delegated = wait_for(lambda: next((row for row in mcp.items("yi_group_read", group_id=group_id, limit=1)
                                           if row["id"] == sent["round_id"] and
                                           row["replies"][0]["state"] == "completed"), None), "群内转交未完成")
        assert delegated["delegated_by"] == parent and delegated["text"] == text and delegated["sender"] == "甲", delegated
        result, = delegated["replies"]
        assert result["slug"] == second and result["text"].endswith("流式后段 · " + text), result
    finally:
        gate.touch()
    assert yi("group", "wait", group_id, parent, "--timeout", "8")["state"] == "completed"
    print("群列表、群外拒绝、成员会话隔离和当前轮次内点名通过。", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, default=APP,
                        help="启用 acp-smoke 的工作台路径。--headless 也可以直接指定 yi.exe")
    parser.add_argument("--headless", action="store_true", help="使用 yi serve 运行无窗口 MCP 验收")
    options = parser.parse_args()

    if options.headless:
        cli = options.app.with_name("yi.exe" if os.name == "nt" else "yi").resolve(strict=True)
    else:
        from smoke_desktop import run_isolated

        app_path = options.app.resolve(strict=True)
        cli = app_path.with_name("yi.exe" if os.name == "nt" else "yi").resolve(strict=True)
        run_isolated()
    with tempfile.TemporaryDirectory(prefix="yi-mcp-smoke-") as directory:
        root = Path(directory).resolve()
        data, fixture, project = (root / name for name in ("数据", "fixture", "示例 项目"))
        for folder in (data, fixture, project):
            folder.mkdir()
        settings = {
            "theme": "system", "accent": "violet", "font": "Microsoft YaHei UI", "size": 14,
            "updates": {"channel": "local"},
            "chat_defaults": {"default_full_access": False},
            "providers": {"codex": False, "antigravity": True, "opencode": False, "codebuddy": False, "pi": False},
            "general": {"language": "zh-CN", "desktop_notifications": False, "notification_sound": False},
        }
        (data / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        (fixture / "bot-defaults").touch()
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("YI_CODE_")}
        env.update(YI_CODE_DATA_DIR=str(data), YI_CODE_ACP_FIXTURE=str(fixture),
                   GIT_CONFIG_GLOBAL=str(root / "gitconfig"), GIT_CONFIG_NOSYSTEM="1")

        def run(*args):
            return subprocess.run([cli, "--json", *args], cwd=root, env=env, capture_output=True,
                                  encoding="utf-8", timeout=15, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)

        def yi(*args):
            process = run(*args)
            assert process.returncode == 0, (args, process.stdout, process.stderr)
            body = json.loads(process.stdout)
            assert body["ok"] is True, (args, body)
            return body["result"]

        host = engine_host(cli, root, env) if options.headless else desktop_host(app_path, root, env)
        with host:
            wait_for(lambda: (process := run("status")).returncode == 0 and
                     not json.loads(process.stdout)["result"]["busy"], "MCP 宿主 CLI 未就绪")
            status = yi("status")
            assert status["background"] is options.headless, status
            catalog = yi("catalog")
            assert [row["agent"] for row in catalog["providers"] if row["enabled"]] == ["antigravity"], catalog
            scratch = next(row["id"] for row in catalog["workspaces"] if row["scratch"])
            yi("project", "add", str(project))
            workspace = yi("workspace", "create", str(project), "--name", "MCP 验收")["id"]
            if not options.headless:
                assert not yi("settings", "set", "default_full_access", "false")["chat_defaults"]["default_full_access"]
                main_session = yi("session", "new", workspace, "--agent", "antigravity", "--name", "主标签页",
                                  "--standalone", "--activate")["session_id"]
            activate = [] if options.headless else ["--activate"]
            seed = yi("session", "new", workspace, "--agent", "antigravity", "--name", "MCP 发件人",
                      "--text", "MCP 模拟身份验收", *activate)
            source = seed["session_id"]
            seeded = yi("session", "wait", source, seed["message_id"], "--timeout", "8")
            assert seeded["state"] == "completed" and seeded["replies"][-1] == "流式后段 · MCP 模拟身份验收", seeded
            if not options.headless:
                assert source != main_session and yi("status")["session_id"] == main_session
            bot_text = "MCP Bot 首条消息"
            bot = yi("bot", "save", "--name", "MCP 模拟 Bot", "--agent", "antigravity", "--text", bot_text)["bot_id"]
            group = yi("group", "create", workspace, "--name", "MCP 验收群", "--agent", "antigravity", "--member", "甲")
            group_id, first = group["group_id"], group["member_id"]
            second = yi("group", "add", group_id, "--agent", "antigravity", "--member", "乙")["member_id"]
            other_group = yi("group", "create", workspace, "--name", "隔离群", "--agent", "antigravity", "--member", "丙")["group_id"]

            with open_mcp(cli, root, env, workspace, source) as mcp:
                mcp.check_tools()
                check_identity(mcp, yi, workspace, source, options.headless)
                catalog = mcp.call("yi_catalog")
                assert catalog == yi("catalog"), catalog
                assert any(row["id"] == workspace for row in catalog["workspaces"]) and catalog["global_bot_count"] == 1, catalog
                names = {row["name"] for row in mcp.items("yi_skill_list")}
                assert "yi-code" in names, names
                skill = mcp.call("yi_skill_read", name="yi-code")
                assert skill["name"] == "yi-code" and "yi_session_create" in skill["content"], skill
                mcp.rejected("yi_skill_read", name="missing-mcp-smoke-skill")
                check_sessions(mcp, yi, fixture, workspace, source, scratch, bot, bot_text)
                check_memory_bot(mcp, workspace, bot, bot_text, source)
                check_schedule(mcp, workspace)
                listed_groups = {row["group_id"] for row in mcp.items("yi_group_list", workspace=workspace)}
                assert {group_id, other_group}.issubset(listed_groups), listed_groups
                created_group = mcp.call(
                    "yi_group_create",
                    name="MCP 托管建群",
                    agent="antigravity",
                    member="主",
                    host=True,
                    model="deep",
                )
                managed_group = created_group["group_id"]
                assert created_group["config"][0]["current"] == "deep", created_group
                added_member = mcp.call(
                    "yi_group_add",
                    group_id=managed_group,
                    agent="antigravity",
                    member="副",
                    model="fast",
                )
                assert added_member["config"][0]["current"] == "fast", added_member
                shown_managed = mcp.call("yi_group_show", group_id=managed_group)
                assert shown_managed["host"] == created_group["member_id"] and shown_managed["member_count"] == 2, shown_managed
                sent_managed = mcp.call("yi_group_send", group_id=managed_group, text="@讨论 托管会话开题")
                assert yi("group", "wait", managed_group, sent_managed["round_id"], "--timeout", "8")["state"] == "completed"
                assert mcp.items("yi_group_read", group_id=managed_group, limit=1)[0]["id"] == sent_managed["round_id"]
                yi("group", "delete", managed_group, "--confirm")

            with open_mcp(cli, root, env, workspace, first) as mcp:
                check_identity(mcp, yi, workspace, first, options.headless)
                check_group(mcp, yi, fixture, workspace, scratch, group_id, first, second, other_group)
            check_bot_selection(yi, cli, root, env, workspace, fixture)
    print("MCP 无窗口验收通过。" if options.headless else "MCP 独立桌面验收通过。", flush=True)


if __name__ == "__main__":
    main()
