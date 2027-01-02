import { applyPatch, type Operation } from "fast-json-patch";
import { Revoked, type Access, type Channel, type Device, type Dial, type Reply, type Request } from "./channel";
import { Pages, type Snapshot } from "./storage";
import type { SyncRequest } from "./sync";

const disconnected = "工作台离线，正在等待重新连接。";
const unknownResult = "连接中断或超时，提交结果未知，请刷新确认。";
const timeout = 20_000;

export class ApiError extends Error {
  code?: string;
  constructor(message: string, code?: string) {
    super(message);
    this.code = code;
  }
}

function update(previous: Snapshot | undefined, reply: Reply): Snapshot | undefined {
  const { revision, patch, base } = reply;
  if (typeof revision !== "string" || !revision) return;
  if ("result" in reply) {
    if (patch !== undefined || base !== undefined) return;
    return { revision, result: reply.result };
  }
  if (!previous || base !== previous.revision || !Array.isArray(patch)) return;
  try {
    const result = patch.length ? applyPatch(previous.result, patch as Operation[], true, false).newDocument : previous.result;
    return { revision, result };
  } catch {
    return;
  }
}

type Pending = { accept: (reply: Reply) => void; cancel: () => void };

// The socket is shared across pages. A watch may reconnect, a write is submitted once.
export class Transport {
  private readonly pages: Pages;
  private readonly lifetime = new AbortController();
  private channel?: Channel;
  private opening?: Promise<Channel>;
  private readonly pending = new Map<number, Pending>();
  private id = 0;

  constructor(private readonly device: Device, private readonly dial: Dial,
    private readonly onStatus: (access?: Access) => void, private readonly onRevoked: () => void) {
    this.pages = new Pages(device.publicKey);
  }

  open(invite?: string) {
    if (this.lifetime.signal.aborted) throw new Error("已断开工作台。");
    if (this.channel) return Promise.resolve(this.channel);
    if (!this.opening) {
      this.opening = this.dial(this.device, invite, (reply) => this.pending.get(reply.id)?.accept(reply), () => {
        this.channel = undefined;
        this.onStatus();
        for (const call of this.pending.values()) call.cancel();
      }, this.lifetime.signal).then((channel) => {
        this.channel = channel;
        this.onStatus(channel.access);
        return channel;
      }).catch((error) => {
        if (!invite && error instanceof Revoked) this.onRevoked();
        throw error;
      }).finally(() => { this.opening = undefined; });
    }
    return this.opening;
  }

  close(flush = true) {
    this.lifetime.abort();
    this.pages.close(flush);
  }

  private nextId() {
    do { this.id = this.id % 0x7fffffff + 1; } while (this.pending.has(this.id));
    return this.id;
  }

  private send(channel: Channel, message: Request) {
    try {
      channel.send(message);
    } catch {
      channel.close();
    }
  }

  private receive(channel: Channel, id: number, message: Request, limit?: number): Promise<Reply> {
    if (channel !== this.channel) throw new Error(disconnected);
    return new Promise((resolve, reject) => {
      const timer = limit ? setTimeout(() => {
        this.pending.get(id)?.cancel();
        if ("view" in message && message.watch) channel.close();
        else this.send(channel, { cancel: id });
      }, limit) : undefined;
      const finish = () => {
        clearTimeout(timer);
        this.pending.delete(id);
      };
      this.pending.set(id, {
        accept(reply) {
          finish();
          if (reply.error) reject(new ApiError(reply.error, reply.code));
          else resolve(reply);
        },
        cancel() {
          finish();
          const write = "view" in message && message.view.method === "POST";
          reject(new Error(write ? unknownResult : disconnected));
        },
      });
      this.send(channel, message);
    });
  }

  async request(path: string, body?: Record<string, unknown>, limit = timeout) {
    const channel = await this.open();
    if (body && channel.access.role !== "operator") throw new Error("当前设备仅有查看权限。");
    const id = this.nextId();
    const view = body ? { method: "POST" as const, path, body } : { method: "GET" as const, path };
    const reply = await this.receive(channel, id, { id, view }, limit);
    return reply.result;
  }

  async watch<T>(path: string, sync: SyncRequest<T>, parse: (result: unknown) => T) {
    const { signal } = sync;
    let last = await this.pages.get(path);
    if (signal.aborted) return;
    if (last && sync.cachedFirst && !this.channel) {
      try {
        sync.push(parse(last.result), true);
      } catch {
        this.pages.put(path);
        last = undefined;
      }
    }
    const channel = await this.open();
    while (!signal.aborted) {
      const id = this.nextId();
      let stopped = false;
      const stop = () => {
        if (stopped) return;
        stopped = true;
        this.pending.get(id)?.cancel();
        if (channel === this.channel) this.send(channel, { cancel: id });
      };
      signal.addEventListener("abort", stop);
      try {
        let request: Request = { id, view: { path, method: "GET" }, watch: true, base: last?.revision };
        while (!signal.aborted) {
          const reply = await this.receive(channel, id, request, "ack" in request ? undefined : timeout);
          if (signal.aborted) return;
          const page = update(last, reply);
          if (!page) {
            // Never apply a patch to an unrelated baseline. Ask for a fresh snapshot.
            this.pages.put(path);
            if (!last) throw new Error("同步版本不匹配，正在重新获取数据。");
            last = undefined;
            break;
          }
          let parsed: T;
          try {
            parsed = parse(page.result);
          } catch (error) {
            this.pages.put(path);
            throw error;
          }
          last = page;
          this.pages.put(path, page);
          sync.push(parsed, false);
          request = { ack: id };
        }
      } finally {
        signal.removeEventListener("abort", stop);
        stop();
      }
    }
  }
}
