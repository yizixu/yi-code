import type { Conversation } from "./api";

export type SyncRequest = {
  controller: AbortController;
  cursor?: string;
  messages?: Conversation["messages"];
  list?: unknown[];
};

export type PageReader<T> = (sync: SyncRequest) => Promise<T>;

// One outstanding read per visible page. A cancelled request cannot advance the next
// subscription's cursor, even if its transport completes after the page changes.
export function pageSync<T>(read: PageReader<T>, apply: (value: T) => void, fail: (reason: unknown) => void,
  busy: (value: boolean) => void) {
  let current: SyncRequest | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let retry = 1000;

  function stop() {
    clearTimeout(timer);
    current?.controller.abort();
    const previous = current && { ...current };
    current = undefined;
    busy(false);
    return previous;
  }

  async function next(sync: SyncRequest) {
    try {
      const value = await read(sync);
      if (current !== sync) return;
      apply(value);
      if (current !== sync) return;
      retry = 1000;
      timer = setTimeout(() => { void next(sync); }, 100);
    } catch (error) {
      if (current !== sync) return;
      fail(error);
      if (current !== sync) return;
      timer = setTimeout(() => start(false), retry);
      retry = Math.min(16000, retry * 2);
    } finally {
      if (current === sync) busy(false);
    }
  }

  // Resume after a short UI operation from the last accepted cursor, so a
  // still-cached pre-write snapshot cannot overwrite the operation receipt.
  function resume(seed?: SyncRequest) {
    stop();
    if (!seed?.cursor) {
      start(false);
      return;
    }
    current = { ...seed, controller: new AbortController() };
    const sync = current;
    timer = setTimeout(() => { void next(sync); }, 100);
  }

  function start(showProgress = true) {
    stop();
    busy(showProgress);
    current = { controller: new AbortController() };
    void next(current);
  }

  return { start, resume, stop };
}
