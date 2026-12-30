export type SyncRequest<T> = {
  signal: AbortSignal;
  cachedFirst: boolean;
  push: (value: T, cached: boolean) => void;
};

export type PageReader<T> = (sync: SyncRequest<T>) => Promise<void>;

// One subscription per visible page. Only the active subscription may publish.
export function pageSync<T>(read: PageReader<T>, apply: (value: T, cached: boolean) => void,
  fail: (reason: unknown) => void, busy: (value: boolean) => void) {
  let current: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let retry = 1000;

  function stop() {
    clearTimeout(timer);
    current?.abort();
    current = undefined;
    busy(false);
  }

  function start(showProgress = true) {
    stop();
    busy(showProgress);
    const controller = new AbortController();
    current = controller;
    void read({
      signal: controller.signal,
      cachedFirst: showProgress,
      push(value, cached) {
        if (current !== controller) return;
        apply(value, cached);
        if (current !== controller) return;
        if (!cached) retry = 1000;
        busy(false);
      },
    }).catch((error) => {
      if (current !== controller) return;
      busy(false);
      fail(error);
      if (current !== controller) return;
      timer = setTimeout(() => start(false), retry);
      retry = Math.min(16_000, retry * 2);
    });
  }

  return { start, stop };
}
