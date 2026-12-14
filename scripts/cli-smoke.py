"""Run the companion CLI against a hidden, isolated ACP test window."""

import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import tempfile
import time

import win32con
import win32gui
import win32process


ROOT = Path(__file__).resolve().parents[1]
RELEASE = ROOT / "target" / "release"
APP = RELEASE / "yi-code-acp-smoke.exe"
CLI = RELEASE / "yi.exe"


def wait_for(read, label):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(0.08)
    raise AssertionError(label)


def find_window(pid):
    handles = []

    def collect(handle, _):
        if win32process.GetWindowThreadProcessId(handle)[1] == pid and \
                win32gui.GetWindowText(handle).startswith("yi-code"):
            handles.append(handle)

    win32gui.EnumWindows(collect, None)
    return next(iter(handles), None)


def main():
    with tempfile.TemporaryDirectory(prefix="yi-cli-smoke-") as directory:
        root = Path(directory).resolve()
        assert root.parent == Path(tempfile.gettempdir()).resolve()
        data = root / "数据"
        fixture = root / "fixture"
        project = root / "示例 项目"
        fixture.mkdir()
        project.mkdir()
        (project / "guide.md").write_text("# 验收\n", encoding="utf-8", newline="\n")
        env = dict(os.environ, YI_CODE_DATA_DIR=str(data), YI_CODE_ACP_FIXTURE=str(fixture))
        env.update(GIT_CONFIG_GLOBAL=str(root / "gitconfig"), GIT_CONFIG_NOSYSTEM="1")
        def git(*args):
            subprocess.run(["git.exe", "-C", project, *args], env=env, check=True, capture_output=True,
                           creationflags=subprocess.CREATE_NO_WINDOW, timeout=10)
        git("init", "-b", "main")
        git("config", "user.name", "yi-cli smoke")
        git("config", "user.email", "yi-cli@example.invalid")
        git("add", "guide.md")
        git("commit", "-m", "test: seed isolated CLI project")
        startup = subprocess.STARTUPINFO()
        startup.dwFlags = subprocess.STARTF_USESHOWWINDOW
        startup.wShowWindow = win32con.SW_HIDE
        app = subprocess.Popen([APP], env=env, startupinfo=startup)
        handle = None

        def run(*args, sender=None):
            child_env = env.copy()
            child_env.pop("YI_CODE_SESSION_ID", None)
            if sender:
                child_env["YI_CODE_SESSION_ID"] = sender
            process = subprocess.run([CLI, "--json", *args], env=child_env, capture_output=True,
                                     encoding="utf-8", timeout=12, creationflags=subprocess.CREATE_NO_WINDOW)
            return process.returncode, json.loads(process.stdout)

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

        try:
            handle = wait_for(lambda: find_window(app.pid), "desktop window")
            read = lambda: run("status")
            wait_for(lambda: (result := read())[0] == 0 and not result[1]["result"]["busy"], "CLI ready")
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
            if handle:
                win32gui.PostMessage(handle, win32con.WM_CLOSE, 0, 0)
            assert app.wait(timeout=12) == 0


if __name__ == "__main__":
    main()
