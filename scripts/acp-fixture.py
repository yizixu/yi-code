"""Local, deterministic ACP peer for the acp-smoke build. No network."""

import json
import os
import subprocess
import sys
import time
import uuid
from pathlib import Path

sys.stdout.reconfigure(encoding="utf-8")
sys.stdin.reconfigure(encoding="utf-8")
cwd = Path.cwd().resolve()
root = Path(os.environ["YI_CODE_ACP_FIXTURE"]).resolve()
assert root.is_dir()
assert cwd.is_relative_to(root.parent)
key = os.environ["YI_CODE_ACP_TEST_SESSION"]
assert Path(key).name == key
resume = key.startswith("resume-") or (root / f"{key}.resume").exists()
unsupported = key.startswith("none-") or (root / f"{key}.disable").exists()
auth = key.startswith("auth-") or (root / "auth-required").exists()
saved = root / f"{key}.json"
trace = root / f"{key}.jsonl"
session = None
prompt = None
permission = None
question = None
cancelled = False
current_model = "fast"
preferences = {}
if (root / "bot-defaults").exists():
    mode = "full-access" if os.environ.get("YI_CODE_ACP_SKIP_PERMISSIONS") == "1" else "ask"
    preferences = {"thought_level": "low", "speed": "default", "mode": mode}


def model_config():
    if unsupported:
        return []
    options = [{
        "id": "test-provider", "name": "推理模型", "category": "model", "type": "select",
        "currentValue": current_model,
        "options": [{"group": "local", "name": "本地模拟", "options": [
            {"value": "fast", "name": "模拟快速"},
            {"value": "deep", "name": "模拟深度"},
            {"value": "denied", "name": "模拟受限"},
        ]}],
    }]
    for key, values in [("thought_level", ["low", "high"]), ("speed", ["default", "priority"]),
                        ("mode", ["ask", "full-access"])]:
        if key in preferences:
            options.append({
                "id": key, "name": key, "category": key, "type": "select", "currentValue": preferences[key],
                "options": [{"value": value, "name": value} for value in values],
            })
    return options


def record(**entry):
    with trace.open("a", encoding="utf-8") as stream:
        stream.write(
            json.dumps({"pid": os.getpid(), **entry}, ensure_ascii=False) + "\n"
        )


def frame(**entry):
    print(json.dumps({"jsonrpc": "2.0", **entry}, ensure_ascii=False), flush=True)


def update(update_type, target=None, **data):
    frame(
        method="session/update",
        params={
            "sessionId": target or session,
            "update": {"sessionUpdate": update_type, **data},
        },
    )


def message(text, kind="agent_message_chunk", target=None):
    update(kind, target=target, content={"type": "text", "text": text})


def finish(reason="end_turn"):
    global prompt
    frame(id=prompt, result={"stopReason": reason})
    prompt = None


def history(text):
    with (root / f"{key}.history").open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(text, ensure_ascii=False) + "\n")


def wait_for_gate(name, *, present):
    path = root / name
    deadline = time.monotonic() + 300
    while path.exists() != present:
        if time.monotonic() >= deadline:
            raise TimeoutError(f"等待验收脚本切换 {name} 超时")
        time.sleep(0.05)


def rich_reply():
    file = str(cwd / "config.toml")
    message("先读取配置，核对当前的超时时间。", "agent_thought_chunk")
    update("tool_call", toolCallId="read-config", title="读取 config.toml", kind="read", status="in_progress", locations=[{"path": file, "line": 1}])
    update("tool_call", toolCallId="edit-config", title="更新超时设置", kind="edit", status="pending", rawInput={"timeout": 30})
    update("tool_call_update", toolCallId="read-config", status="completed", rawOutput={"timeout": 10})
    update("tool_call_update", toolCallId="edit-config", status="completed", content=[{"type": "diff", "path": file, "oldText": "timeout = 10\n", "newText": "timeout = 30\n"}])
    message("\n\n".join(f"核对步骤 {i}。" for i in range(1, 9)), "agent_thought_chunk")
    for chunk in ["## 配置摘要\n\n将 **请求超", "时** 调整为 `30` 秒。\n\n- 读取配置\n- 更新参数\n\n", "| 参数 | 值 |\n| --- | --- |\n| timeout | 30 |\n\n```toml\n", "timeout = 30\n```\n"]:
        message(chunk)


record(start=str(cwd), worker_pid=os.getppid())
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    params = request.get("params", {})
    request_id = request.get("id")
    if method in {"session/new", "session/load", "session/resume"}:
        servers = params.get("mcpServers") or []
        yi_servers = [item for item in servers if item.get("name") == "yi-code"]
        assert len(yi_servers) <= 1, servers
        if yi_servers:
            server = yi_servers[0]
            assert server["args"] == ["--mcp-worker"]
            assert Path(server["command"]).is_file()
            supplied = {entry["name"]: entry["value"] for entry in server["env"]}
            assert supplied["YI_CODE_SESSION_ID"] == key
            for name in ("YI_CODE_SESSION_ID", "YI_CODE_WORKSPACE_ID", "YI_CODE_DATA_DIR", "YI_CODE_CLI"):
                if name in os.environ:
                    assert supplied[name] == os.environ[name]
                else:
                    assert supplied.get(name)
    if method == "session/prompt" and params["prompt"][0].get("text", "").startswith("[yi-code CLI]\n"):
        instructions, text = params["prompt"][0]["text"].split("\n[/yi-code CLI]\n\n", 1)
        assert f"session_id={key}" in instructions and "workspace_id=" in instructions, instructions
        if "YI_CODE_SESSION_ID" in os.environ:
            assert os.environ["YI_CODE_SESSION_ID"] == key
        workspace = os.environ.get("YI_CODE_WORKSPACE_ID")
        if "YI_CODE_CLI" in os.environ:
            identity = subprocess.check_output(
                [os.environ["YI_CODE_CLI"], "whoami", "--json"],
                encoding="utf-8", timeout=8, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
            )
            identity = json.loads(identity)["result"]
            assert identity["session_id"] == key
            workspace = identity["workspace_id"]
        record(cli_injected=True, workspace=workspace, instructions=instructions)
        params["prompt"][0]["text"] = text
    if method == "session/prompt" and params["prompt"][0].get("text", "").startswith("[yi-code 群聊]\n"):
        context, text = params["prompt"][0]["text"].split("\n[/yi-code 群聊]\n\n", 1)
        record(group_context=context)
        params["prompt"][0]["text"] = text
    record(request=request)
    if method == "initialize":
        assert params["protocolVersion"] == 1
        assert params["clientInfo"]["name"] == "yi-code"
        caps = params.get("clientCapabilities", {})
        assert not any(caps.get("fs", {}).values()) and not caps.get("terminal")
        assert caps.get("elicitation") == {"form": {}}
        frame(
            id=request_id,
            result={
                "protocolVersion": 1,
                "agentInfo": {"name": "yi-fixture", "version": "1"},
                "agentCapabilities": {
                    "mcpCapabilities": {"http": True},
                    "loadSession": not resume and not unsupported,
                    "sessionCapabilities": {"resume": {}}
                    if resume and not unsupported
                    else {},
                },
            },
        )
    elif method == "session/new":
        assert Path(params["cwd"]).resolve() == cwd
        if auth:
            frame(
                id=request_id,
                error={"code": -32000, "message": "Authentication required"},
            )
            continue
        session = str(uuid.uuid4())
        saved.write_text(json.dumps({"id": session, "cwd": str(cwd)}), encoding="utf-8")
        frame(id=request_id, result={"sessionId": session, "configOptions": model_config()})
    elif method in {"session/load", "session/resume"}:
        state = json.loads(saved.read_text(encoding="utf-8"))
        assert Path(params["cwd"]).resolve() == cwd == Path(state["cwd"])
        assert not unsupported and method == (
            "session/resume" if resume else "session/load"
        )
        assert params["sessionId"] == state["id"]
        session = state["id"]
        current_model = state.get("model", "fast")
        # Antigravity switches permissions by restarting with different launch flags.
        restored = state.get("preferences", {})
        restored.pop("mode", None)
        preferences.update(restored)
        message("错误会话回放", target="wrong")
        if method == "session/load":
            log = root / f"{key}.history"
            for line in log.read_text(encoding="utf-8").splitlines() if log.exists() else []:
                text = json.loads(line)
                message(text, "user_message_chunk")
                if text == "检查配置渲染":
                    rich_reply()
                elif text.startswith("[yi-code 异步协作结果]\n"):
                    message("已汇总协作结果")
                elif text == "合成流式回复":
                    message("流式前段 · ")
                    update("tool_call", toolCallId="replayed-stream", title="合成进度", status="completed")
                    message("流式后段 · " + text)
                else:
                    message("历史回放 · " + text)
            record(history_replayed=True)
            wait_for_gate("hold-load", present=False)
        frame(id=request_id, result={"configOptions": model_config()})
    elif method == "session/set_config_option":
        assert params["sessionId"] == session and prompt is None
        config_id = params["configId"]
        if config_id in preferences:
            choice = next(option for option in model_config() if option["id"] == config_id)
            assert params["value"] in [item["value"] for item in choice["options"]]
            preferences[config_id] = params["value"]
        else:
            assert config_id == "test-provider" and params["value"] in ("fast", "deep", "denied")
        if params["value"] == "denied":
            frame(id=request_id, error={"code": -32602, "message": "模型不可用"})
            continue
        if config_id == "test-provider":
            current_model = params["value"]
        saved.write_text(json.dumps({"id": session, "cwd": str(cwd), "model": current_model,
                                     "preferences": preferences}), encoding="utf-8")
        frame(id=request_id, result={"configOptions": model_config()})
    elif method == "session/prompt":
        assert params["sessionId"] == session
        text = params["prompt"][0].get("text", "")
        if prompt is not None:
            assert permission is None
            if text == "拒绝这条插话":
                frame(id=request_id, error={"code": -32603, "message": "模拟插话未接受"})
                continue
            if text.startswith("[yi-code 异步协作结果]\n"):
                if (root / "no-steering-support").exists():
                    frame(id=request_id, error={"code": -32603, "message": "Session already has an active prompt"})
                    continue
                if (root / "reject-notification-steer").exists():
                    frame(id=request_id, error={"code": -32603, "message": "模拟通知插话拒绝"})
                    continue
                finish()
                prompt = request_id
                history(text)
                wait_for_gate("hold-notification", present=False)
                message("已汇总协作结果")
                if not (root / "hold-steered-turn").exists():
                    finish()
                continue
            assert text in {"插话内容", "插话后完成"}
            finish()
            prompt = request_id
            history(text)
            message("模拟收到插话")
            if text == "插话后完成":
                finish()
            continue
        prompt = request_id
        record(prompt_model=current_model, **preferences)
        cancelled = False
        history(text)
        if text == "模拟错误":
            frame(
                id=prompt,
                error={
                    "code": -32603,
                    "message": "故意触发",
                    "data": "不得显示的模拟敏感错误载荷",
                },
            )
            prompt = None
        elif text == "检查配置渲染":
            rich_reply()
            finish()
        elif text == "检查原生子代理":
            update("tool_call", toolCallId=f"native-{prompt}", title="Run spawn_agent", status="in_progress",
                   rawInput={"description": "检查依赖"})
            update("tool_call_update", toolCallId=f"native-{prompt}", status="completed")
            message("已检查依赖")
            finish()
        elif text in ("更新任务步骤", "完成任务步骤"):
            done = text == "完成任务步骤"
            steps = [
                {"title": "构建拖动排序引擎", "status": "done"},
                {"title": "为侧栏、标签和队列接入拖动排序", "status": "done" if done else "in_progress"},
                {"title": "验证排序结果", "status": "done" if done else "pending"},
            ]
            call_id = f"steps-{prompt}"
            update("tool_call", toolCallId=call_id, title="Run update_steps", status="in_progress", rawInput={"steps": steps})
            update("tool_call_update", toolCallId=call_id, status="completed")
            message("步骤已全部完成" if done else "正在接入拖动排序。")
            finish()
        elif text == "任务计划演示":
            update(
                "plan",
                entries=[
                    {"content": "梳理 ACP v1 与 Codex App-Server 任务计划协议字段", "priority": "medium", "status": "completed"},
                    {"content": "对接 Codex turn/plan/updated 与 Markdown 计划流式增量", "priority": "medium", "status": "completed"},
                    {"content": "在对话输入框上方实现统一可折叠任务进度卡片", "priority": "high", "status": "in_progress"},
                    {"content": "补充多状态自动展开/收起与全链路单测", "priority": "medium", "status": "pending"},
                    {"content": "编译 Release 版本并验证真实渲染效果", "priority": "low", "status": "pending"},
                ],
                _meta={"explanation": "按协议层 -> 状态层 -> 界面层分步推进"},
            )
            message("已拆解本次任务为 5 个步骤，当前正在执行第 3 步：**实现统一可折叠任务进度卡片**。")
            finish()
        elif text == "任务计划完成":
            update(
                "plan",
                entries=[
                    {"content": "梳理 ACP v1 与 Codex App-Server 任务计划协议字段", "priority": "medium", "status": "completed"},
                    {"content": "对接 Codex turn/plan/updated 与 Markdown 计划流式增量", "priority": "medium", "status": "completed"},
                    {"content": "在对话输入框上方实现统一可折叠任务进度卡片", "priority": "high", "status": "completed"},
                    {"content": "补充多状态自动展开/收起与全链路单测", "priority": "medium", "status": "completed"},
                    {"content": "编译 Release 版本并验证真实渲染效果", "priority": "low", "status": "completed"},
                ],
                _meta={"explanation": "全部步骤已执行并验证通过"},
            )
            message("所有 5 项任务均已完成并通过验证！")
            finish()
        elif text == "群内接力验收":
            message("@乙 ")
            message("请核对进度")
            finish()
        elif text == "请核对进度":
            message("@甲 已完成核对")
            finish()
        elif text == "已完成核对":
            message("@乙 请再核对一次")
            finish()
        elif text == "群内用户点名验收":
            message("@我 ")
            message("请确认最终结果")
            finish()
        elif text == "模拟断开":
            sys.exit(0)
        elif text == "取消等待回复":
            continue
        elif text.startswith("验收附件") or not text:
            message("已收到附件消息")
            finish()
        elif text in {"回答表单", "跳过表单", "取消表单", "仅取消提问"}:
            question = f"question-{prompt}"
            frame(id=question, method="elicitation/create", params={
                "sessionId": session,
                "mode": "form",
                "message": "请确认本次构建参数。",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "channel": {
                            "type": "string", "title": "发布渠道",
                            "oneOf": [
                                {"const": "stable", "title": "稳定版", "description": "面向正式环境"},
                                {"const": "beta", "title": "试用版", "description": "先在测试环境验证"},
                            ],
                        },
                        "jobs": {"type": "integer", "title": "并行任务数", "minimum": 1},
                        "targets": {"type": "array", "title": "目标平台",
                                    "items": {"type": "string", "enum": ["Windows", "Linux"]},
                                    "minItems": 1},
                        "report": {"type": "boolean", "title": "生成报告"},
                        "note": {"type": "string", "title": "备注"},
                    },
                    "required": ["channel", "jobs", "targets"],
                },
            })
        elif text == "插话验收":
            message("原回复正在进行")
            continue
        elif text == "滚动验收":
            wait_for_gate("hold-first-reply", present=False)
            current_model = "deep"
            update("config_option_update", configOptions=model_config())
            for index in range(45):
                message(f"消息序号 {index:02d}\n\n")
            wait_for_gate("hold-scroll", present=False)
            message("滚动验收末段")
            finish()
        elif text in {"允许写入", "拒绝写入", "取消审批", "关窗审批", "断线审批"}:
            tool = {
                "toolCallId": f"tool-{prompt}",
                "title": "写入合成文件",
                "kind": "edit",
            }
            file = cwd / f"{text}.txt"
            locations = [{"path": str(file)}]
            update("tool_call", **tool, status="pending", locations=locations)
            message("错误会话消息", target="wrong")
            if text == "关窗审批":
                marker = root / f"{key}.detached"
                child = subprocess.Popen(
                    [
                        sys.executable,
                        "-c",
                        "import sys,time; from pathlib import Path; time.sleep(300); Path(sys.argv[1]).touch()",
                        str(marker),
                    ],
                    creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                record(child=child.pid)
            opts = [
                {
                    "optionId": "fixture-reject",
                    "name": "Reject once",
                    "kind": "reject_once",
                },
                {"optionId": "fixture-allow", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "fixture-reject-always", "name": "Always reject", "kind": "reject_always"},
                {"optionId": "fixture-allow-always", "name": "Always allow", "kind": "allow_always"},
            ]
            frame(
                id="foreign",
                method="session/request_permission",
                params={
                    "sessionId": "wrong",
                    "toolCall": {**tool, "title": "错误会话审批"},
                    "options": opts,
                },
            )
            permission = f"permission-{prompt}"
            frame(
                id=permission,
                method="session/request_permission",
                params={
                    "sessionId": session,
                    "toolCall": {
                        **tool,
                        "locations": locations,
                        "rawInput": {"path": str(file)},
                    },
                    "options": opts,
                },
            )
        elif text.startswith("[yi-code 异步协作结果]\n"):
            wait_for_gate("hold-notification", present=False)
            message("已汇总协作结果")
            finish()
        else:
            message("流式前段 · ")
            update(
                "tool_call",
                toolCallId=f"stream-{prompt}",
                title="合成进度",
                status="in_progress",
            )
            gate = {
                "合成流式回复": "continue-stream",
                "紧凑模式验收": "continue-compact",
                "队列等待": "continue-queue",
            }.get(text)
            if gate:
                wait_for_gate(gate, present=True)
            message("流式后段 · " + text)
            update(
                "tool_call_update", toolCallId=f"stream-{prompt}", status="completed"
            )
            finish()
            if text in ("合成流式回复", "队列等待"):
                record(finished=text)
    elif method == "session/cancel":
        assert params["sessionId"] == session
        cancelled = True
        if permission is None and question is None:
            finish("cancelled")
    elif request_id == "foreign":
        assert request["result"]["outcome"] == {"outcome": "cancelled"}
        if text == "断线审批":
            sys.exit(0)
    elif question is not None and request_id == question:
        result = request.get("result", {})
        record(answered=result)
        expected = {"回答表单": "accept", "跳过表单": "decline", "取消表单": "cancel", "仅取消提问": "cancel"}[text]
        assert result.get("action") == expected
        question = None
        if text == "仅取消提问":
            assert not cancelled
            message("提问已取消")
            finish()
        elif expected == "cancel":
            if cancelled:
                finish("cancelled")
        else:
            message("表单已提交" if expected == "accept" else "表单已跳过")
            finish()
    elif request_id == permission:
        outcome = request["result"]["outcome"]
        if outcome["outcome"] == "cancelled":
            permission = None
            if cancelled:
                finish("cancelled")
            continue
        choice = outcome["optionId"]
        assert not cancelled and choice in {option["optionId"] for option in opts}
        allowed = choice in {"fixture-allow", "fixture-allow-always"}
        if allowed:
            file.write_text("APPROVAL-ACP-GIT\n", encoding="utf-8")
        update(
            "tool_call_update",
            toolCallId=tool["toolCallId"],
            status="completed" if allowed else "failed",
        )
        message("模拟写入完成" if allowed else "模拟拒绝完成")
        permission = None
        finish()
