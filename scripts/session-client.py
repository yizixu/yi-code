"""在终端只读订阅已有会话。宿主断开后重新连接，直至按 Ctrl+C。"""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import time


def show(snapshot):
    lines = [
        f"\n{snapshot['name']} ({snapshot['session_id']}) · {snapshot['status']}",
        f"未读：{'是' if snapshot['unread'] else '否'} · "
        f"可插话：{'是' if snapshot['can_steer'] else '否'} · "
        f"当前轮次：{snapshot['active_turn_id'] or '无'}",
        f"待发 {len(snapshot['queue'])} · 待审批 {len(snapshot['approvals'])} · "
        f"待回答 {len(snapshot['questions'])}",
    ]
    if snapshot['error']:
        lines.append(f"会话错误：{snapshot['error']}")
    for message in snapshot['messages']:
        role = "用户" if message['role'] == "user" else "助手"
        prefix = "[…] " if message['truncated'] else ""
        lines.append(f"{role}：{prefix}{message['text']}")
    print("\n".join(lines), flush=True)


def watch(command):
    latest = None
    last_error = None
    delay = 1
    while True:
        error = "订阅已断开"
        with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              encoding="utf-8") as process:
            try:
                for line in process.stdout:
                    if not line.endswith("\n"):
                        break
                    packet = json.loads(line)
                    if not packet['ok']:
                        if packet['code'] not in ('disconnected', 'timeout', 'busy'):
                            raise ValueError(packet['error'])
                        error = packet['error']
                        break
                    delay = 1
                    last_error = None
                    snapshot = packet['result']
                    # 重连先收到完整快照，只有内容变化时才再次显示。
                    if snapshot != latest:
                        show(snapshot)
                        latest = snapshot
            finally:
                if process.poll() is None:
                    process.kill()

        if error != last_error:
            print(f"{error}。正在重连…", file=sys.stderr, flush=True)
            last_error = error
        time.sleep(delay)
        delay = min(delay * 2, 5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("session_id", help="会话 ID 或 provider_session_id")
    parser.add_argument("--data-dir", type=Path, required=True, help="运行中宿主的数据目录")
    parser.add_argument("--yi", default="yi", help="yi 可执行文件路径，默认从 PATH 查找")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    try:
        watch([args.yi, "--json", "--data-dir", args.data_dir, "session", "watch", args.session_id])
    except KeyboardInterrupt:
        return 0
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"订阅失败：{error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
