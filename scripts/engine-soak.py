"""用启用 acp-smoke 的 yi.exe 在临时数据目录验证多客户端订阅。"""

import argparse
from contextlib import ExitStack
from importlib import import_module
import json
import math
import os
from pathlib import Path
from statistics import mean
import subprocess
import sys
import tempfile
import time


FIRST = "合成流式回复"
SECOND = "队列等待"
FRONT = "流式前段 · "
BACK = "流式后段 · "


def check_soak(cli, root, data, fixture, env, duration, clients):
    smoke = import_module("cli-smoke")

    def yi(*args):
        proc = subprocess.run([cli, "--json", "--data-dir", data, *args], cwd=root, env=env,
                              stdin=subprocess.DEVNULL, capture_output=True, encoding="utf-8",
                              timeout=15, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
        assert proc.returncode == 0, (args, proc.stdout, proc.stderr)
        packet = json.loads(proc.stdout)
        assert packet["ok"] is True, (args, packet)
        return packet["result"]

    with smoke.MCP_SMOKE.engine_host(cli, root, env) as engine, ExitStack() as watches:
        slug = yi("session", "new", "scratch", "--agent", "antigravity", "--standalone",
                  "--name", "引擎长测", "--wait")["session_id"]
        trace = fixture / f"{slug}.jsonl"
        assert trace.is_file(), "没有生成模拟 ACP 记录，请检查 yi.exe 是否启用了 acp-smoke"
        stream_gate = fixture / "continue-stream"
        queue_gate = fixture / "continue-queue"
        expected = []
        timings = {label: [] for label in ("首段推送", "队列推送", "排队消息启动", "完成推送")}

        def prompts():
            result = []
            # 模拟 ACP 可能正在追加最后一行，只读取完整记录。
            for line in trace.read_bytes().split(b"\n")[:-1]:
                request = json.loads(line).get("request", {})
                if request.get("method") == "session/prompt":
                    result.append(request["params"]["prompt"][0]["text"])
            return result

        def connect():
            return [watches.enter_context(smoke.watch_session(cli, env, slug)) for _ in range(clients)]

        def agree(readers, label, matches):
            snapshots = [read(f"{label}（客户端 {index}）", matches) for index, read in enumerate(readers, 1)]
            first = snapshots[0]
            assert all(snapshot == first for snapshot in snapshots), (label, snapshots)
            assert isinstance(first["unread"], bool), first
            assert first["active_turn_id"] == next(iter(first["active_messages"]), None), first
            return first

        def streaming(snapshot, message):
            return (snapshot["status"] == "running" and snapshot["active_turn_id"] == message
                    and snapshot["messages"] and snapshot["messages"][-1]["text"] == FRONT)

        def idle(snapshot):
            return (snapshot["status"] in ("ready", "unread") and not snapshot["active_messages"]
                    and not snapshot["queue"] and not snapshot["can_steer"])

        def receipt(message, state, timeout):
            result = yi("session", "wait", slug, message, "--timeout", str(timeout))
            assert result["message_id"] == message and result["state"] == state, result
            return result

        readers = connect()
        agree(readers, "首次订阅", idle)
        start = time.monotonic()
        deadline = start + duration
        print(f"开始长测，宿主 PID {engine.pid}，读端 {clients} 个，目标 {duration:g} 秒。", flush=True)
        while not expected or time.monotonic() < deadline:
            reconnect = not expected
            stream_gate.unlink(missing_ok=True)
            queue_gate.unlink(missing_ok=True)
            assert engine.poll() is None, ("yi serve 提前退出", engine.returncode)

            sent = time.monotonic()
            first = yi("session", "send", slug, "--text", FIRST)["message_id"]
            agree(readers, "首段推送", lambda s: streaming(s, first))
            timings["首段推送"].append(time.monotonic() - sent)

            sent = time.monotonic()
            second = yi("session", "send", slug, "--text", SECOND)["message_id"]
            queued = agree(readers, "队列推送", lambda s: streaming(s, first) and s["queue"])
            assert [(item["id"], item["text"]) for item in queued["queue"]] == [(second, SECOND)], queued
            timings["队列推送"].append(time.monotonic() - sent)

            # 首轮让所有订阅者退出。重连后保留同一批读端持续接收更新。
            if reconnect:
                watches.close()
            sent = time.monotonic()
            stream_gate.touch()
            expected.extend((FIRST, SECOND))
            smoke.wait_for(lambda: prompts() == expected, "队列未按顺序投递：" + slug)
            timings["排队消息启动"].append(time.monotonic() - sent)
            assert receipt(first, "completed", 8)["replies"] == [FRONT, BACK + FIRST]
            receipt(second, "running", 0)

            if reconnect:
                connected_at = time.monotonic()
                readers = connect()
            resumed = agree(readers, "排队消息开始执行", lambda s: streaming(s, second))
            assert not resumed["queue"], resumed
            if reconnect:
                print(f"读端退出后队列继续推进，所有读端重连同步用时 {(time.monotonic() - connected_at) * 1000:.1f} 毫秒。",
                      flush=True)

            sent = time.monotonic()
            queue_gate.touch()
            agree(readers, "完成推送", lambda s: idle(s) and s["messages"]
                  and s["messages"][-1]["text"] == BACK + SECOND)
            timings["完成推送"].append(time.monotonic() - sent)
            assert yi("session", "mark-read", slug)["cleared"]
            agree(readers, "跨端标记已读", lambda s: idle(s) and not s["unread"])
            assert receipt(second, "completed", 8)["replies"] == [FRONT, BACK + SECOND]
            actual = prompts()
            assert actual == expected, ("ACP 投递次数或顺序不符", expected, actual)

            remaining = deadline - time.monotonic()
            if remaining > 0:
                time.sleep(min(1, remaining))

        elapsed = time.monotonic() - start

    print(f"通过 {len(expected) // 2} 轮，实际用时 {elapsed:.1f} 秒，ACP 收到 {len(expected)} 条消息。")
    for label, samples in timings.items():
        print(f"{label}耗时（毫秒）平均 {mean(samples) * 1000:.1f}，最大 {max(samples) * 1000:.1f}。")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--yi", type=Path, required=True, help="启用 acp-smoke 的 yi.exe 路径")
    parser.add_argument("--seconds", type=float, default=60, help="持续时间，默认 60 秒")
    parser.add_argument("--clients", type=int, default=3, help="同时订阅的客户端数，默认 3")
    args = parser.parse_args()
    if not math.isfinite(args.seconds) or args.seconds <= 0 or args.clients < 2:
        parser.error("持续时间必须为有限的正数，客户端至少两个")
    cli = args.yi.resolve()
    if not cli.is_file():
        parser.error(f"找不到 yi.exe：{cli}")

    sys.stdout.reconfigure(encoding="utf-8")
    with tempfile.TemporaryDirectory(prefix="yi-engine-soak-") as directory:
        root = Path(directory).resolve()
        data = root / "数据"
        fixture = root / "fixture"
        data.mkdir()
        fixture.mkdir()
        settings = {"providers": {"antigravity": True, "codex": False, "opencode": False,
                                  "codebuddy": False, "pi": False}}
        (data / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("YI_CODE_")}
        env.update(YI_CODE_DATA_DIR=str(data), YI_CODE_ACP_FIXTURE=str(fixture),
                   GIT_CONFIG_GLOBAL=str(root / "gitconfig"), GIT_CONFIG_NOSYSTEM="1")
        check_soak(cli, root, data, fixture, env, args.seconds, args.clients)


if __name__ == "__main__":
    main()
