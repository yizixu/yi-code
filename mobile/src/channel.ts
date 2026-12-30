import { Handshake, Noise_25519_ChaChaPoly_BLAKE2s as suite, X25519, type TransportState } from "salty-crypto";

export type Device = { origin: string; host: string; publicKey: string; secretKey: string };
export type Access = { name: string; role: "operator" | "viewer"; workspace?: string | null };
export type Workbench = Device & Access;
export type Reply = {
  id: number;
  result?: unknown;
  revision?: string;
  base?: string;
  patch?: unknown[];
  error?: string;
  code?: string;
};
export type View = { method: "GET" | "POST"; path: string; body?: Record<string, string | undefined> };
export type Request = { id: number; view: View; watch?: boolean; base?: string } | { cancel: number } | { ack: number };
export type Channel = { access: Access; send: (request: Request) => void; close: () => void };
export type Dial = (device: Device, invite: string | undefined, onReply: (reply: Reply) => void,
  onClose: () => void, signal: AbortSignal) => Promise<Channel>;

const encoder = new TextEncoder();
const fragmentSize = 60_000;
const maxBytes = 16 * 1024 * 1024;

export function encode(bytes: Uint8Array) {
  return btoa(String.fromCharCode(...bytes)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function decode(value: string) {
  const encoded = value.replace(/-/g, "+").replace(/_/g, "/");
  const binary = atob(encoded + "=".repeat((4 - encoded.length % 4) % 4));
  return Uint8Array.from(binary, (char) => char.charCodeAt(0));
}

function isKey(value: unknown): value is string {
  return typeof value === "string" && /^[A-Za-z0-9_-]{43}$/.test(value) && encode(decode(value)) === value;
}

function isOrigin(origin: string) {
  try {
    const url = new URL(origin);
    return url.protocol === "https:" && url.port !== "0" && url.origin === origin;
  } catch {
    return false;
  }
}

function validName(value: unknown) {
  return typeof value === "string" && !!value && value === value.trim() && [...value].length <= 48
    && !/[\/\\\u0000-\u001f\u007f-\u009f]/.test(value);
}

function validAccess(value: Access) {
  return validName(value.name) && (value.role === "operator" || value.role === "viewer")
    && (value.workspace == null || typeof value.workspace === "string");
}

export function isWorkbench(value: Workbench) {
  return !!value && validAccess(value) && isOrigin(value.origin) && isKey(value.host)
    && isKey(value.publicKey) && isKey(value.secretKey);
}

export function pair(link: string): { device: Device; invite: string } {
  try {
    const match = /^(https:\/\/[^/?#]+)\/#pair=([A-Za-z0-9_-]{1,4096})$/.exec(link);
    if (!match || match[0] !== link || !isOrigin(match[1])) throw new Error();
    const bytes = decode(match[2]);
    if (encode(bytes) !== match[2]) throw new Error();
    const data = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
    if (data.v !== 2 || !isKey(data.host) || !isKey(data.invite) || !validName(data.name)) throw new Error();
    const keys = X25519.generateKeypair();
    return {
      device: { origin: match[1], host: data.host, publicKey: encode(keys.public), secretKey: encode(keys.secret) },
      invite: data.invite,
    };
  } catch {
    throw new Error("配对链接无效，请扫描或粘贴完整的 HTTPS 配对链接。");
  }
}

// Each Noise message is one binary WebSocket frame. UTF-8 sequences may span frames.
export function framing(transport: TransportState, send: (packet: Uint8Array) => void) {
  const decoder = new TextDecoder("utf-8", { fatal: true });
  let total = 0;
  let text = "";
  return {
    write(value: object) {
      const data = encoder.encode(JSON.stringify(value));
      if (data.length > maxBytes) throw new Error("请求过大。");
      for (let offset = 0; offset < data.length; offset += fragmentSize) {
        const bytes = data.subarray(offset, offset + fragmentSize);
        const part = new Uint8Array(bytes.length + 1);
        part[0] = offset + bytes.length < data.length ? 1 : 0;
        part.set(bytes, 1);
        send(transport.send.encrypt(part));
      }
    },
    read(packet: Uint8Array) {
      const part = transport.recv.decrypt(packet);
      total += part.length - 1;
      if (part.length < 2 || part.length > fragmentSize + 1 || part[0] > 1 || total > maxBytes) throw new Error("无效的分片。");
      text += decoder.decode(part.subarray(1), { stream: part[0] === 1 });
      if (part[0] === 1) return;
      const value = JSON.parse(text);
      text = "";
      total = 0;
      if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("响应格式无效。");
      return value;
    },
  };
}

export class Revoked extends Error {}

export const dial: Dial = (device, invite, onReply, onClose, signal) => new Promise((resolve, reject) => {
  const handshake = new Handshake(suite, "IK", "initiator", {
    staticKeypair: { public: decode(device.publicKey), secret: decode(device.secretKey) },
    remoteStaticPublicKey: decode(device.host),
  });
  const socket = new WebSocket(device.origin.replace(/^https:/, "wss:") + "/v2/client/" + device.host);
  socket.binaryType = "arraybuffer";
  let frames: ReturnType<typeof framing> | undefined;
  let ready = false;
  let closed = false;
  const timeout = setTimeout(() => close(new Error("连接工作台超时，请检查主机是否在线。")), 20_000);
  const abort = () => close();
  function close(error = new Error("工作台离线，正在等待重新连接。")) {
    if (closed) return;
    closed = true;
    clearTimeout(timeout);
    signal.removeEventListener("abort", abort);
    socket.close();
    if (ready) onClose();
    else reject(error);
  }
  signal.addEventListener("abort", abort);
  socket.onerror = () => close();
  socket.onclose = () => close();
  socket.onopen = () => {
    try {
      socket.send(handshake.writeMessage(new Uint8Array()).packet);
    } catch {
      close(new Error("无法与工作台建立加密连接。"));
    }
  };
  socket.onmessage = (event) => {
    if (closed) return;
    try {
      if (!(event.data instanceof ArrayBuffer)) throw new Error();
      const packet = new Uint8Array(event.data);
      if (!frames) {
        const { finished, message } = handshake.readMessage(packet);
        if (!finished || message.length) throw new Error();
        frames = framing(finished, (bytes) => socket.send(bytes));
        frames.write({ name: "手机", kind: "mobile", invite });
        invite = undefined;
        return;
      }
      const data = frames.read(packet);
      if (!data) return;
      if (ready) {
        if (!Number.isSafeInteger(data.id)) throw new Error();
        onReply(data);
        return;
      }
      if (data.error) {
        close(data.code === "forbidden" ? new Revoked(data.error) : new Error(data.error));
        return;
      }
      if (data.host !== device.host || !validAccess(data)) throw new Error();
      ready = true;
      clearTimeout(timeout);
      const { role, name, workspace } = data;
      resolve({ access: { role, name, workspace }, send: frames.write, close });
    } catch {
      close(new Error("工作台身份或加密数据校验失败，请检查配对链接。"));
    }
  };
});
