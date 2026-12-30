import { expect, test } from "nsh/test";
import { Handshake, Noise_25519_ChaChaPoly_BLAKE2s as suite, X25519 } from "salty-crypto";
import { framing } from "./channel";
import { revisionOf } from "./storage";

test("Noise IK 手机握手和双向收发", () => {
  const hostKey = X25519.generateKeypair();
  const host = new Handshake(suite, "IK", "responder", { staticKeypair: hostKey });
  const device = new Handshake(suite, "IK", "initiator", { remoteStaticPublicKey: hostKey.public });
  host.readMessage(device.writeMessage(new Uint8Array()).packet);
  const response = host.writeMessage(new Uint8Array());
  const ready = device.readMessage(response.packet);
  const text = new TextEncoder().encode("双向通信");
  expect(host.remoteStaticPublicKey).toEqual(device.staticKeypair.public);
  expect(response.finished!.recv.decrypt(ready.finished!.send.encrypt(text))).toEqual(text);
  expect(ready.finished!.recv.decrypt(response.finished!.send.encrypt(text))).toEqual(text);
  const packets: Uint8Array[] = [];
  const sender = framing(response.finished!, (part) => packets.push(part));
  const receiver = framing(ready.finished!, () => {});
  const data = { message: "中文😀".repeat(12_000) };
  sender.write(data);
  expect(packets.length).toBe(3);
  expect(receiver.read(packets[0])).toBe(undefined);
  expect(receiver.read(packets[1])).toBe(undefined);
  expect(receiver.read(packets[2])).toEqual(data);
});

test("本机快照摘要按键名排序，与 Rust 引擎同步", async () => {
  const view = { z: "中文", entries: [{ x: 1, a: true }] };
  const ordered = '{"entries":[{"a":true,"x":1}],"z":"中文"}';
  expect(await revisionOf(view)).toBe(crypto.createHash("sha256").update(ordered).digest("hex"));
});
