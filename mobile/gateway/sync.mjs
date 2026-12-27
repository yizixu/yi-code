import { randomUUID } from 'node:crypto';
import { isDeepStrictEqual } from 'node:util';
import { GatewayError } from './yi.mjs';

// A cursor names one exact projection. Keep only the current and last delivered
// snapshots. Requests already waiting hold their own base even on a slow link.
function changes(base, current) {
  const { data, cursor } = current;
  const field = data.projects ? 'projects' : 'sessions';
  if (base && data[field]) {
    const old = base.data[field];
    const next = data[field];
    let offset = 0;
    while (offset < old.length && offset < next.length && isDeepStrictEqual(old[offset], next[offset])) offset++;
    let suffix = 0;
    while (suffix < Math.min(old.length, next.length) - offset &&
      isDeepStrictEqual(old.at(-suffix - 1), next.at(-suffix - 1))) suffix++;
    return { ...data, cursor, base: base.cursor, offset, remove: old.length - offset - suffix,
      [field]: next.slice(offset, next.length - suffix) };
  }
  const { messages, ...summary } = data;
  if (!base || !messages) return { ...data, cursor };
  const old = base.data.messages;
  const match = old.findIndex(item => isDeepStrictEqual(item, messages[0]));
  const drop = match < 0 ? 0 : match;
  let keep = 0;
  while (drop + keep < old.length && keep < messages.length &&
    isDeepStrictEqual(old[drop + keep], messages[keep])) keep++;
  const tail = messages.slice(keep);
  const previous = old[drop + keep];
  let append;
  if (previous && tail.length && previous.role === tail[0].role &&
      previous.truncated === tail[0].truncated && previous.timestamp === tail[0].timestamp &&
      tail[0].text.startsWith(previous.text)) {
    append = tail.shift().text.slice(previous.text.length);
  }
  return { ...summary, cursor, base: base.cursor, drop, keep, append, messages: tail };
}

export function createSubscriptions(client) {
  const feeds = new Map();

  function open(key, page) {
    if (feeds.size >= 32) throw new GatewayError(503, '订阅数量已达上限，请稍后重试');
    const controller = new AbortController();
    const feed = { controller, waiting: new Set() };
    feeds.set(key, feed);
    void (async () => {
      try {
        for await (const data of client.watchPage(page, controller.signal)) {
          if (controller.signal.aborted) return;
          if (isDeepStrictEqual(feed.current?.data, data)) continue;
          feed.current = { cursor: randomUUID(), data };
          for (const wake of feed.waiting) wake();
        }
        throw new GatewayError(503, '引擎订阅断开，正在重连');
      } catch (error) {
        if (controller.signal.aborted) return;
        feeds.delete(key);
        feed.error = error;
        for (const wake of feed.waiting) wake();
      }
    })();
    return feed;
  }

  async function read(key, page, cursor, response) {
    if (cursor !== 'start' && !/^[a-f0-9-]{36}$/u.test(cursor)) throw new GatewayError(400, '无效的同步游标');
    const feed = feeds.get(key) ?? open(key, page);
    clearTimeout(feed.idle);
    try {
      const base = [feed.current, feed.delivered].find(item => item?.cursor === cursor);
      if (!feed.current || feed.current.cursor === cursor) {
        await new Promise(resolve => {
          const wake = () => {
            clearTimeout(timer);
            response.off('close', wake);
            feed.waiting.delete(wake);
            resolve();
          };
          const timer = setTimeout(wake, 20_000);
          response.once('close', wake);
          feed.waiting.add(wake);
        });
      }
      if (response.destroyed) return;
      if (feed.error) throw feed.error;
      if (!feed.current) throw new GatewayError(504, '等待引擎快照超时');
      if (feed.current.cursor === cursor) return;
      feed.delivered = feed.current;
      return changes(base, feed.current);
    } finally {
      // Allow the next authenticated HTTP request to reuse this IPC subscription.
      if (!feed.waiting.size && !feed.error) {
        clearTimeout(feed.idle);
        feed.idle = setTimeout(() => {
          if (feeds.get(key) === feed) feeds.delete(key);
          feed.controller.abort();
        }, 3000).unref();
      }
    }
  }

  return {
    read,
    close() {
      for (const feed of feeds.values()) {
        clearTimeout(feed.idle);
        feed.controller.abort();
      }
      feeds.clear();
    },
  };
}
