import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { parseArgs } from 'node:util';
import { createGateway } from './server.mjs';
import { createPairing, createPairingPage } from './pairing.mjs';
import { createYiClient } from './yi.mjs';

const { values: options } = parseArgs({ options: {
  workspace: { type: 'string' },
  'all-workspaces': { type: 'boolean' },
  yi: { type: 'string', default: process.env.YI_CODE_CLI },
  ssh: { type: 'string', default: 'gcp' },
  origin: { type: 'string' },
} });
if (!options.yi || !/^[a-z0-9][\w.-]*$/i.test(options.ssh) ||
    !options.origin?.startsWith('https://') || new URL(options.origin).origin !== options.origin) {
  throw new Error('请指定 (--all-workspaces | --workspace ID) --yi 路径 --origin https://主机:端口 [--ssh 主机别名]');
}

// CLI 与授权文件必须使用同一个工作台数据目录。
process.env.YI_CODE_DATA_DIR ||= join(process.env.LOCALAPPDATA, 'yi-code', 'data');
const client = createYiClient(options);
const { projects } = await client.listWorkspaces();
const scope = options.workspace ? `${projects[0].name} / ${projects[0].workspaces[0].name}` : '全部项目和工作区（含独立对话）';
const pairing = createPairing({
  file: join(process.env.YI_CODE_DATA_DIR, 'mobile-authorizations.json'),
  origin: options.origin,
  workspace: options.workspace,
});
const gateway = createGateway({ client, pairing });
let connected = false;
const page = createPairingPage(pairing, options.origin, scope, () => connected);
gateway.listen(8787, '127.0.0.1');
await once(gateway, 'listening');
page.listen(8788, '127.0.0.1');
await once(page, 'listening');
console.log('本机配对页 http://127.0.0.1:8788/');

let tunnel;
let stopping = false;
function closeTunnel(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  try {
    child.stdin.end('bye\n');
  } catch {}
  setTimeout(() => child.kill(), 1_500).unref();
}
function stop() {
  if (stopping) return;
  stopping = true;
  closeTunnel(tunnel);
  gateway.close();
  page.close();
}
process.on('SIGINT', stop);
process.on('SIGTERM', stop);
if (!process.stdin.isTTY) {
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', chunk => {
    if (/\bbye\b/.test(chunk)) stop();
  });
  process.stdin.unref();
}

// SSH 断开时重新连接，独立的本机配对页始终留在电脑上。
while (!stopping) {
  tunnel = spawn('ssh', [
    '-T', '-o', 'BatchMode=yes', '-o', 'ExitOnForwardFailure=yes',
    '-o', 'ServerAliveInterval=20', '-o', 'ServerAliveCountMax=3', '-o', 'ConnectTimeout=30',
    '-R', '127.0.0.1:18787:127.0.0.1:8787', options.ssh,
    // IAP 断线或工作台重启时，仅 bash 退出不会关闭半开连接上的 sshd 转发。
    // 收到退出通知或心跳超时后主动结束父进程 sshd-session，立即释放 18787 供新隧道接管。
    `exec bash -c 'echo ready; while read -r -t 25 ping && [ "$ping" = ping ]; do echo pong; done; kill -TERM $PPID 2>/dev/null || true'`,
  ], { windowsHide: true, stdio: ['pipe', 'pipe', 'inherit'] });
  const child = tunnel;
  let lastReply = Date.now();
  child.stdin.on('error', () => child.kill());
  child.stdout.on('data', () => {
    lastReply = Date.now();
    connected = true;
  });
  const heartbeat = setInterval(() => {
    if (Date.now() - lastReply > 35_000) child.kill();
    else child.stdin.write('ping\n');
  }, 10_000);
  await once(child, 'close');
  clearInterval(heartbeat);
  connected = false;
  if (!stopping) {
    console.error('SSH 隧道已断开，5 秒后重连');
    await delay(5_000, undefined, { ref: false });
  }
}
