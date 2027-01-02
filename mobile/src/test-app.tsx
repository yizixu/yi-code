// NSH's headless network fixtures drive the same view requests and subscription
// logic as the device. Only this test entry point adapts them to a mock channel.
import { host, mount } from "nsh";
import { App } from "./app";
import { Revoked, type Dial, type View } from "./channel";

const dial: Dial = async (device, invite, reply, close, lifetime) => {
  if (host.params.offline) throw new Error("工作台离线");
  if (host.params.revoked || invite?.startsWith("x")) throw new Revoked("邀请已失效");
  const active = new Map<number, { view: View; base?: string; signal: AbortController }>();
  lifetime.addEventListener("abort", close);
  async function read(id: number, view: View, base?: string) {
    const subscription = active.get(id);
    const response = await fetch(device.origin + view.path, {
      method: view.method,
      body: view.body && JSON.stringify(view.body),
      signal: subscription?.signal.signal,
      headers: { "X-Base": base ?? "start" },
    }).catch((error) => {
      if (!subscription?.signal.signal.aborted && !lifetime.aborted) throw error;
    });
    if (!response || subscription?.signal.signal.aborted || lifetime.aborted) return;
    if (response.status === 204) {
      void read(id, view, base);
      return;
    }
    const data = await response.json();
    if (!response.ok) {
      const code = response.status === 403 ? "forbidden" : response.status === 409 ? "conflict" : "error";
      reply({ id, error: data.error, code });
      return;
    }
    if (!subscription) {
      reply({ id, result: data });
      return;
    }
    const { revision = "idle", patch, ...result } = data;
    subscription.base = revision;
    if (patch) reply({ id, patch, base: data.base, revision });
    else reply({ id, result, revision });
  }
  return {
    access: { name: device.host.startsWith("B") ? "办公室" : "笔记本", role: host.params.viewer ? "viewer" : "operator" },
    close,
    send(request) {
      if ("cancel" in request) {
        active.get(request.cancel)?.signal.abort();
        active.delete(request.cancel);
      } else if ("ack" in request) {
        const current = active.get(request.ack);
        if (current && current.base !== "idle") {
          setTimeout(() => {
            if (!current.signal.signal.aborted) void read(request.ack, current.view, current.base);
          }, 100);
        }
      } else {
        if (request.watch) active.set(request.id, { view: request.view, signal: new AbortController() });
        void read(request.id, request.view, request.base);
      }
    },
  };
};

mount(() => App(dial));
