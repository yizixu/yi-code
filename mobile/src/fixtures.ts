import { encode } from "./channel";

export const origin = "https://desktop.test";
export const hostKey = encode(new Uint8Array(32).fill(1));
export const invite = encode(new Uint8Array(32).fill(2));
export const publicKey = encode(new Uint8Array(32).fill(3));
const secretKey = encode(new Uint8Array(32).fill(4));
export const device = { origin, name: "笔记本", role: "operator", host: hostKey, publicKey, secretKey };
export const storage = { devices: JSON.stringify({ devices: [device], active: hostKey }) };

export function invitation(host = hostKey, code = invite) {
  const json = JSON.stringify({ v: 2, name: "测试主机", host, invite: code });
  return origin + "/#pair=" + encode(new TextEncoder().encode(json));
}
