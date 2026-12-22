export function createHost() {
  let link = null;
  let startupError = false;
  // Headless NSH tests run this module without a browser.
  if (typeof location !== "undefined" && location.hash) {
    const initial = location.href;
    try {
      history.replaceState(history.state, "", location.pathname + location.search);
      link = initial;
    } catch {
      startupError = true;
    }
  }

  const scanner = typeof location !== "undefined"
    && location.origin === "https://yi-code.invalid"
    && typeof window !== "undefined" && window === window.top
    ? window.YiCodeScanner : undefined;
  const canScan = typeof scanner?.startScan === "function" && typeof scanner?.takeScanResult === "function";

  return {
    async call(name) {
      if (name === "pair.startup") {
        const result = { link, canScan, startupError };
        link = null;
        startupError = false;
        return result;
      }
      if (name === "pair.scan" && canScan) {
        try {
          if (!scanner.startScan()) throw new Error();
          // The native bridge starts ScanKit asynchronously. Take its result exactly once.
          for (;;) {
            const result = scanner.takeScanResult();
            if (result) {
              const data = JSON.parse(result);
              if (data.error || (data.link !== null && typeof data.link !== "string")) throw new Error();
              return data.link;
            }
            await new Promise((resolve) => setTimeout(resolve, 200));
          }
        } catch {
          throw new Error("扫码失败，请重试。");
        }
      }
      throw new Error("当前环境不支持此配对操作。");
    },
  };
}
