import { Storage } from "nsh";
import { isWorkbench, type Workbench } from "./channel";

const devicesKey = "devices";
const cacheKey = (key: string) => "pages:" + key;

function readDevices(stored?: string | null): { devices: Workbench[]; active?: string } {
  if (!stored) return { devices: [] };
  const { devices, active } = JSON.parse(stored);
  if (!Array.isArray(devices) || !devices.every(isWorkbench)) throw new Error("工作台记录损坏，请重新配对。");
  return { devices, active };
}

export async function savedDevices() {
  return readDevices(await Storage.getItem(devicesKey));
}

export function observeDevices(changed: (devices: Workbench[]) => void) {
  return Storage.on("change", ({ key, value }) => {
    if (key == null || key === devicesKey) changed(readDevices(value).devices);
  });
}

export async function remember(devices: Workbench[], active?: string) {
  try {
    if (devices.length) await Storage.setItem(devicesKey, JSON.stringify({ devices, active }));
    else await Storage.removeItem(devicesKey);
  } catch {
    throw new Error("本机无法保存工作台记录，请检查应用存储空间与权限。");
  }
}

export function clearPages(device: Workbench) {
  return Storage.removeItem(cacheKey(device.publicKey));
}

export type Snapshot = { revision: string; result: unknown };

// The host sorts object keys before calculating a revision. The mobile view
// schemas contain only string keys and safe integer numbers. Only read disk
// snapshots need rechecking here, live replies already use authenticated frames.
export async function revisionOf(result: unknown) {
  const json = JSON.stringify(result, (_, item) => {
    if (!item || typeof item !== "object" || Array.isArray(item)) return item;
    return Object.fromEntries(Object.keys(item).sort().map((key) => [key, item[key]]));
  });
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(json));
  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

// One bounded cache per device key. A replacement pairing gets a separate cache.
export class Pages {
  private readonly key: string;
  private readonly pages = new Map<string, Snapshot>();
  private readonly loaded: Promise<void>;
  private timer?: ReturnType<typeof setTimeout>;
  private closed = false;

  constructor(publicKey: string) {
    this.key = cacheKey(publicKey);
    this.loaded = this.load().catch(() => { this.pages.clear(); });
  }

  private async load() {
    const stored = await Storage.getItem(this.key);
    if (!stored || this.closed) return;
    for (const [path, snapshot] of JSON.parse(stored)) {
      if (typeof path === "string" && typeof snapshot?.revision === "string" && "result" in snapshot
        && snapshot.revision === await revisionOf(snapshot.result)) {
        this.pages.set(path, snapshot);
      }
    }
  }

  async get(path: string) {
    await this.loaded;
    return this.pages.get(path);
  }

  put(path: string, page?: Snapshot) {
    if (this.closed) return;
    this.pages.delete(path);
    if (page) this.pages.set(path, page);
    if (this.pages.size > 12) {
      const oldest = [...this.pages.keys()].find((key) => key !== "/v1/workspaces");
      if (oldest) this.pages.delete(oldest);
    }
    if (this.timer === undefined) this.timer = setTimeout(() => this.save(), 500);
  }

  private save() {
    this.timer = undefined;
    // NSH storage is shared with credentials and limited to 5 MB. Prefer the
    // directory and recent pages, skipping exceptionally large conversations.
    const lines: string[] = [];
    let budget = 768 * 1024;
    const latest = [...this.pages].reverse();
    const directory = latest.findIndex(([key]) => key === "/v1/workspaces");
    if (directory > 0) latest.unshift(...latest.splice(directory, 1));
    for (const entry of latest) {
      const line = JSON.stringify(entry);
      if (line.length > budget) continue;
      budget -= line.length;
      lines.unshift(line);
    }
    void Storage.setItem(this.key, "[" + lines.join(",") + "]").catch(() => {});
  }

  close(flush: boolean) {
    this.closed = true;
    if (this.timer !== undefined) {
      clearTimeout(this.timer);
      if (flush) this.save();
    }
    this.pages.clear();
  }
}
