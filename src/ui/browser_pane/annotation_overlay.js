(() => {
  if (window.__yiCodeAnnotation) {
    return;
  }

  const OVERLAY_ATTR = "data-yicode-annotation-ui";
  const INPUT_LAYER_ATTR = "data-yicode-annotation-input";
  const Z_INDEX_OVERLAY = 2147483646;
  const CONTENT_LAYER_Z = 1;
  const CHROME_LAYER_Z = 10;
  const MAX_MARQUEE_ELEMENTS = 20;
  const STROKE_SEGMENTS_PER_PATH = 100;
  const HTML_PREVIEW_MAX_CHARS = 500;
  const PRIMARY = "var(--yi-primary)";
  const PRIMARY_FILL = "color-mix(in srgb, var(--yi-primary) 10%, transparent)";
  const REGION_FILL = "color-mix(in srgb, var(--yi-primary) 6%, transparent)";
  const PAGE_ISOLATED_EVENTS = [
    "pointerdown",
    "focusin",
    "focusout",
    "wheel",
    "touchstart",
    "touchmove",
  ];

  const SHADOW_CSS = `
    :host {
      --yi-font-sans: "Segoe UI", -apple-system, BlinkMacSystemFont, system-ui, sans-serif;
      --yi-font-mono: "Cascadia Code", "JetBrains Mono", Consolas, ui-monospace, monospace;
      --yi-radius: 10px;
      --yi-background: #0f111a;
      --yi-foreground: #e5e7eb;
      --yi-popover: #161926;
      --yi-popover-foreground: #f3f4f6;
      --yi-primary: #7c6ef6;
      --yi-primary-foreground: #ffffff;
      --yi-muted: rgba(255, 255, 255, 0.06);
      --yi-muted-foreground: #9ca3af;
      --yi-accent: rgba(255, 255, 255, 0.08);
      --yi-accent-foreground: #f9fafb;
      --yi-border: rgba(255, 255, 255, 0.12);
      --yi-input: rgba(255, 255, 255, 0.14);
      --yi-ring: #7c6ef6;
      color: var(--yi-foreground);
      font-family: var(--yi-font-sans);
    }
    * { box-sizing: border-box; border-color: var(--yi-border); }
    button, input, select, textarea { font: inherit; }
    button:focus-visible, input:focus-visible, select:focus-visible, textarea:focus-visible {
      outline: 2px solid color-mix(in srgb, var(--yi-ring) 72%, transparent);
      outline-offset: -2px;
    }
    [hidden] { display: none !important; }
    .yi-root {
      position: fixed; inset: 0; font-family: var(--yi-font-sans);
      color: var(--yi-foreground); pointer-events: none;
    }
    .yi-toolbar {
      pointer-events: auto; position: fixed; top: 10px; left: 50%;
      transform: translateX(-50%); display: flex; align-items: center; gap: 2px;
      border-radius: var(--yi-radius); border: 1px solid var(--yi-border);
      background: color-mix(in srgb, var(--yi-popover) 95%, transparent);
      padding: 4px; color: var(--yi-popover-foreground);
      box-shadow: 0 10px 25px -5px rgba(0,0,0,0.35), 0 4px 10px -2px rgba(0,0,0,0.2);
      backdrop-filter: blur(20px); -webkit-backdrop-filter: blur(20px);
      z-index: ${CHROME_LAYER_Z};
    }
    .yi-btn {
      display: inline-flex; height: 28px; cursor: pointer; align-items: center;
      justify-content: center; gap: 5px; border-radius: calc(var(--yi-radius) - 3px);
      border: 1px solid transparent; background: transparent; padding: 0 8px;
      font-size: 12px; font-weight: 500; color: var(--yi-foreground); outline: none;
      white-space: nowrap; transition: background 120ms ease, color 120ms ease;
    }
    .yi-btn:hover { background: var(--yi-accent); color: var(--yi-accent-foreground); }
    .yi-btn:disabled { pointer-events: none; opacity: 0.5; }
    .yi-tool-btn { height: 30px; padding: 0 10px; font-size: 13px; }
    .yi-tool-btn.is-active {
      background: color-mix(in srgb, var(--yi-primary) 16%, transparent);
      color: var(--yi-primary);
    }
    .yi-tool-kbd {
      font-family: var(--yi-font-mono); font-size: 10px; opacity: 0.65;
      padding: 1px 4px; border-radius: 4px; background: var(--yi-muted);
    }
    .yi-toolbar-sep {
      width: 1px; height: 18px; margin: 0 3px; background: var(--yi-border);
    }
    .yi-close-btn {
      height: 30px; width: 28px; padding: 0; color: var(--yi-muted-foreground);
    }
    .yi-label {
      position: fixed; pointer-events: none; white-space: nowrap; text-overflow: ellipsis;
      overflow: hidden; max-width: 280px; border-radius: 6px;
      background: var(--yi-primary); color: var(--yi-primary-foreground);
      padding: 2px 7px; font-family: var(--yi-font-mono); font-size: 11px; font-weight: 600;
      box-shadow: 0 4px 12px rgba(0,0,0,0.28); z-index: ${CONTENT_LAYER_Z};
    }
    .yi-editor {
      pointer-events: auto; position: fixed; display: none;
      max-height: calc(100vh - 16px); width: min(360px, calc(100vw - 16px));
      flex-direction: column; overflow: hidden;
      border-radius: calc(var(--yi-radius) + 2px); border: 1px solid var(--yi-border);
      background: color-mix(in srgb, var(--yi-popover) 96%, transparent);
      color: var(--yi-popover-foreground);
      box-shadow: 0 20px 40px -10px rgba(0,0,0,0.45), 0 6px 14px -4px rgba(0,0,0,0.25);
      backdrop-filter: blur(20px); -webkit-backdrop-filter: blur(20px);
      z-index: ${CHROME_LAYER_Z};
    }
    .yi-composer-row { display: flex; align-items: flex-start; gap: 8px; padding: 8px; }
    .yi-adjust-btn {
      height: 32px; width: 32px; flex-shrink: 0; padding: 0;
      background: var(--yi-muted); color: var(--yi-muted-foreground);
    }
    .yi-adjust-btn:hover { background: var(--yi-accent); color: var(--yi-accent-foreground); }
    .yi-adjust-btn[aria-expanded="true"] {
      background: color-mix(in srgb, var(--yi-primary) 16%, transparent);
      color: var(--yi-primary);
    }
    .yi-comment-wrap { min-width: 0; flex: 1; position: relative; }
    .yi-comment {
      width: 100%; min-height: 32px; max-height: 96px; resize: none;
      overflow-y: hidden; border: 0; border-bottom: 1px solid transparent;
      background: transparent; padding: 6px 0; font-family: var(--yi-font-sans);
      font-size: 13px; line-height: 20px; color: var(--yi-foreground); outline: none;
    }
    .yi-comment::placeholder { color: var(--yi-muted-foreground); }
    .yi-comment:focus { border-bottom-color: var(--yi-primary); outline: none; }
    .yi-drag-handle {
      display: none; height: 32px; width: 22px; flex-shrink: 0; cursor: grab;
      user-select: none; border: 0; background: transparent; padding: 0;
      font-size: 16px; font-weight: 700; line-height: 20px; color: var(--yi-muted-foreground);
    }
    .yi-submit-btn {
      height: 32px; flex-shrink: 0; padding: 0 12px;
      border: 1px solid var(--yi-primary); background: var(--yi-primary);
      color: var(--yi-primary-foreground);
      box-shadow: 0 1px 3px rgba(0,0,0,0.2);
    }
    .yi-submit-btn:hover { filter: brightness(1.08); background: var(--yi-primary); color: var(--yi-primary-foreground); }
    .yi-style-panel {
      display: none; max-height: min(210px, calc(100vh - 180px)); overflow: auto;
      border-top: 1px solid var(--yi-border);
      background: color-mix(in srgb, var(--yi-muted) 60%, transparent);
      padding: 0 12px;
    }
    .yi-style-section {
      display: grid; gap: 6px; border-top: 1px solid var(--yi-border); padding: 8px 0;
    }
    .yi-style-section:first-child { border-top: 0; }
    .yi-field {
      display: grid; min-height: 28px; grid-template-columns: 78px minmax(0, 1fr);
      align-items: center; gap: 8px; font-size: 12px; font-weight: 500;
      color: var(--yi-muted-foreground);
    }
    .yi-ctrl {
      height: 28px; min-width: 0; width: 100%; appearance: none;
      border-radius: 6px; border: 1px solid var(--yi-input);
      background: var(--yi-background); padding: 0 8px;
      font-family: var(--yi-font-mono); font-size: 12px; color: var(--yi-foreground);
      outline: none;
    }
    .yi-unit-wrap { position: relative; min-width: 0; }
    .yi-unit-tag {
      pointer-events: none; position: absolute; top: 50%; right: 8px;
      transform: translateY(-50%); font-family: var(--yi-font-mono);
      font-size: 11px; color: var(--yi-muted-foreground);
    }
    .yi-color-box {
      display: grid; height: 28px; grid-template-columns: 22px minmax(0, 1fr);
      align-items: center; gap: 6px; border-radius: 6px;
      border: 1px solid var(--yi-input); background: var(--yi-background); padding: 0 6px;
    }
    .yi-color-swatch {
      width: 18px; height: 18px; padding: 0; border: 0; border-radius: 4px;
      overflow: hidden; background: transparent; cursor: pointer;
    }
    .yi-color-text {
      min-width: 0; width: 100%; border: 0; background: transparent;
      font-family: var(--yi-font-mono); font-size: 12px; color: var(--yi-foreground);
      outline: none;
    }
    .yi-dim-grid {
      display: grid; grid-template-columns: 78px minmax(0, 1fr); gap: 8px; align-items: center;
    }
    .yi-dim-labels {
      display: grid; gap: 10px; font-size: 12px; font-weight: 500;
      color: var(--yi-muted-foreground);
    }
    .yi-dim-ctrls {
      position: relative; display: grid; gap: 4px; padding-left: 24px;
    }
    .yi-aspect-btn {
      position: absolute; left: 0; top: 50%; transform: translateY(-50%);
      width: 18px; height: 38px; padding: 0;
    }
    .yi-aspect-btn.is-locked {
      background: color-mix(in srgb, var(--yi-primary) 16%, transparent);
      color: var(--yi-primary);
    }
    .yi-aspect-btn:not(.is-locked) {
      background: var(--yi-muted); color: var(--yi-muted-foreground);
    }
  `;

  let idSeq = 0;
  const nextId = (prefix) => `${prefix}_${++idSeq}`;
  let activeSession = null;
  let currentTheme = null;

  const postToHost = (payload) => {
    try {
      if (window.chrome && window.chrome.webview && window.chrome.webview.postMessage) {
        window.chrome.webview.postMessage(JSON.stringify(payload));
      } else if (window.webkit?.messageHandlers?.yiCode) {
        window.webkit.messageHandlers.yiCode.postMessage(JSON.stringify(payload));
      }
    } catch (_) {}
  };

  const applyThemeVars = (host, theme) => {
    if (!theme) return;
    host.style.colorScheme = theme.colorScheme || "dark";
    const map = {
      "--yi-radius": theme.radius,
      "--yi-background": theme.background,
      "--yi-foreground": theme.foreground,
      "--yi-popover": theme.popover,
      "--yi-popover-foreground": theme.popoverForeground,
      "--yi-primary": theme.primary,
      "--yi-primary-foreground": theme.primaryForeground,
      "--yi-muted": theme.muted,
      "--yi-muted-foreground": theme.mutedForeground,
      "--yi-accent": theme.accent,
      "--yi-accent-foreground": theme.accentForeground,
      "--yi-border": theme.border,
      "--yi-input": theme.input,
      "--yi-ring": theme.ring,
    };
    for (const [k, v] of Object.entries(map)) {
      if (v) host.style.setProperty(k, v);
    }
  };

  const isAnnotationNode = (el) =>
    el instanceof Element && el.closest(`[${OVERLAY_ATTR}]`) !== null;

  // T3 Code PickTarget.ts: descend into open Shadow DOM roots.
  const pickElementAtPoint = (scope, x, y, isExcluded) => {
    if (!scope || typeof scope.elementsFromPoint !== "function") return null;
    for (const candidate of scope.elementsFromPoint(x, y)) {
      if (!scope.contains(candidate) || isExcluded(candidate)) continue;
      const inner =
        candidate.shadowRoot &&
        pickElementAtPoint(candidate.shadowRoot, x, y, isExcluded);
      return inner || candidate;
    }
    return null;
  };

  const pickFromPoint = (x, y) =>
    pickElementAtPoint(
      document,
      x,
      y,
      (el) =>
        isAnnotationNode(el) ||
        el.hasAttribute(INPUT_LAYER_ATTR) ||
        el === document.documentElement ||
        el === document.body,
    );

  const rectFromDomRect = (r) => ({
    x: r.left,
    y: r.top,
    width: r.width,
    height: r.height,
  });

  const normalizeRect = (x0, y0, x1, y1) => ({
    x: Math.min(x0, x1),
    y: Math.min(y0, y1),
    width: Math.abs(x1 - x0),
    height: Math.abs(y1 - y0),
  });

  const isUsableRect = (r) => r.width >= 3 && r.height >= 3;

  const unionRects = (rects, padding = 20) => {
    if (!rects || rects.length === 0) return null;
    let left = Infinity;
    let top = Infinity;
    let right = -Infinity;
    let bottom = -Infinity;
    for (const r of rects) {
      if (r.x < left) left = r.x;
      if (r.y < top) top = r.y;
      if (r.x + r.width > right) right = r.x + r.width;
      if (r.y + r.height > bottom) bottom = r.y + r.height;
    }
    return {
      x: left - padding,
      y: top - padding,
      width: right - left + padding * 2,
      height: bottom - top + padding * 2,
    };
  };

  const isTopLayer = (el) => {
    try {
      return el.matches(":popover-open, :modal, :fullscreen");
    } catch (_) {
      return false;
    }
  };

  // T3 Code PickPreload.ts: clip element bounds against viewport and scrolling ancestors.
  const visibleElementRect = (el) => {
    const r = el.getBoundingClientRect();
    let left = Math.max(0, r.left);
    let top = Math.max(0, r.top);
    let right = Math.min(document.documentElement.clientWidth, r.right);
    let bottom = Math.min(document.documentElement.clientHeight, r.bottom);
    if (getComputedStyle(el).position !== "fixed" && !isTopLayer(el)) {
      for (let anc = el.parentElement; anc; anc = anc.parentElement) {
        if (anc === document.body || anc === document.documentElement) break;
        const style = getComputedStyle(anc);
        if (style.display !== "contents") {
          const b = anc.getBoundingClientRect();
          const clipLeft = b.left + anc.clientLeft;
          const clipTop = b.top + anc.clientTop;
          if (style.overflowX !== "visible") {
            left = Math.max(left, clipLeft);
            right = Math.min(right, clipLeft + anc.clientWidth);
          }
          if (style.overflowY !== "visible") {
            top = Math.max(top, clipTop);
            bottom = Math.min(bottom, clipTop + anc.clientHeight);
          }
        }
        if (isTopLayer(anc)) break;
      }
    }
    return {
      x: left,
      y: top,
      width: Math.max(0, right - left),
      height: Math.max(0, bottom - top),
    };
  };

  const describeRawElement = (el) => {
    const tag = el.tagName.toLowerCase();
    const id = el.id ? `#${el.id.trim().replace(/\s+/g, "-")}` : "";
    const classes =
      el instanceof HTMLElement && typeof el.className === "string"
        ? el.className
            .trim()
            .split(/\s+/)
            .filter((c) => c && !c.includes(":"))
            .slice(0, 2)
            .map((name) => `.${name}`)
            .join("")
        : "";
    return `${tag}${id}${classes}`;
  };

  const buildSelectorPath = (el) => {
    const parts = [];
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 4) {
      const tag = cur.tagName.toLowerCase();
      if (tag === "html" || tag === "body") break;
      if (cur.id) {
        parts.unshift(`${tag}#${cur.id.trim().replace(/\s+/g, "-")}`);
        break;
      }
      let part = tag;
      if (typeof cur.className === "string" && cur.className.trim()) {
        const cls = cur.className
          .trim()
          .split(/\s+/)
          .filter((c) => c && !c.includes(":"))
          .slice(0, 2);
        if (cls.length) part += "." + cls.join(".");
      }
      parts.unshift(part);
      cur = cur.parentElement;
      depth += 1;
    }
    return parts.join(" > ") || describeRawElement(el);
  };

  const captureElementMetadata = (el) => {
    const tagName = el.tagName.toLowerCase();
    const selector = buildSelectorPath(el);
    const rawText = (
      el.innerText ||
      el.getAttribute("aria-label") ||
      el.getAttribute("placeholder") ||
      el.getAttribute("alt") ||
      ""
    )
      .replace(/\s+/g, " ")
      .trim();
    const text = rawText.length > 80 ? rawText.slice(0, 80) + "…" : rawText;
    const rawHtml = (el.outerHTML || "").replace(/\s+/g, " ").trim();
    const htmlPreview =
      rawHtml.length > HTML_PREVIEW_MAX_CHARS
        ? rawHtml.slice(0, HTML_PREVIEW_MAX_CHARS) + "…"
        : rawHtml;
    let styles = "";
    try {
      const cs = getComputedStyle(el);
      const summary = [
        `display:${cs.display}`,
        `font:${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily.split(",")[0]}`,
        `color:${cs.color}`,
        cs.backgroundColor && cs.backgroundColor !== "rgba(0, 0, 0, 0)"
          ? `bg:${cs.backgroundColor}`
          : "",
        cs.borderRadius && cs.borderRadius !== "0px" ? `radius:${cs.borderRadius}` : "",
      ].filter(Boolean);
      styles = summary.join("; ");
    } catch (_) {}
    return {
      tagName,
      selector,
      text,
      htmlPreview,
      styles,
    };
  };

  // T3 Code AnnotationStroke.ts: chunked quadratic Bezier path builder.
  const startStroke = (pt) => ({
    points: [pt],
    minX: pt.x,
    minY: pt.y,
    maxX: pt.x,
    maxY: pt.y,
    openPath: `M ${pt.x} ${pt.y}`,
    openSegments: 0,
  });

  const addStrokePoint = (geom, pt) => {
    const prev = geom.points[geom.points.length - 1];
    let closedPath = null;
    if (geom.points.length > 1) {
      const midX = (prev.x + pt.x) / 2;
      const midY = (prev.y + pt.y) / 2;
      geom.openPath += ` Q ${prev.x} ${prev.y} ${midX} ${midY}`;
      geom.openSegments += 1;
      if (geom.openSegments === STROKE_SEGMENTS_PER_PATH) {
        closedPath = geom.openPath;
        geom.openPath = `M ${midX} ${midY}`;
        geom.openSegments = 0;
      }
    }
    geom.points.push(pt);
    geom.minX = Math.min(geom.minX, pt.x);
    geom.minY = Math.min(geom.minY, pt.y);
    geom.maxX = Math.max(geom.maxX, pt.x);
    geom.maxY = Math.max(geom.maxY, pt.y);
    return closedPath;
  };

  const openStrokePath = (geom) => {
    const last = geom.points[geom.points.length - 1];
    return `${geom.openPath} L ${last.x} ${last.y}`;
  };

  const strokeBounds = (geom, width) => {
    const pad = width + 3;
    return {
      x: geom.minX - pad,
      y: geom.minY - pad,
      width: geom.maxX - geom.minX + pad * 2,
      height: geom.maxY - geom.minY + pad * 2,
    };
  };

  const createBox = (color, fill) => {
    const node = document.createElement("div");
    node.setAttribute(OVERLAY_ATTR, "");
    node.style.cssText = [
      "position:fixed",
      "pointer-events:none",
      `border:2px solid ${color}`,
      `background:${fill}`,
      "border-radius:3px",
      "box-sizing:border-box",
      "display:none",
      `z-index:${CONTENT_LAYER_Z}`,
    ].join(";");
    return node;
  };

  const positionBox = (node, rect) => {
    if (!rect || rect.width <= 0 || rect.height <= 0) {
      node.style.display = "none";
      return;
    }
    node.style.display = "block";
    node.style.transform = `translate(${rect.x}px, ${rect.y}px)`;
    node.style.width = `${rect.width}px`;
    node.style.height = `${rect.height}px`;
  };

  const createLabel = () => {
    const label = document.createElement("div");
    label.setAttribute(OVERLAY_ATTR, "");
    label.className = "yi-label";
    label.style.display = "none";
    return label;
  };

  const createSvgIcon = (viewBox, size, paths) => {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("viewBox", viewBox);
    svg.setAttribute("width", String(size));
    svg.setAttribute("height", String(size));
    svg.setAttribute("fill", "none");
    svg.setAttribute("stroke", "currentColor");
    svg.setAttribute("stroke-width", "1.7");
    svg.setAttribute("stroke-linecap", "round");
    svg.setAttribute("stroke-linejoin", "round");
    svg.setAttribute("aria-hidden", "true");
    for (const d of paths) {
      const p = document.createElementNS("http://www.w3.org/2000/svg", "path");
      p.setAttribute("d", d);
      svg.appendChild(p);
    }
    return svg;
  };

  const rgbToHex = (value) => {
    const m = /rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)/i.exec(value || "");
    if (!m) return null;
    const hex = (n) => Math.max(0, Math.min(255, Number(n))).toString(16).padStart(2, "0");
    return `#${hex(m[1])}${hex(m[2])}${hex(m[3])}`;
  };

  // Isolate keys typed inside our closed shadow root from page capture listeners.
  const isolateOverlayKey = (event) => {
    if (!activeSession || !(event.target instanceof Element) || !isAnnotationNode(event.target))
      return;
    activeSession.handleOverlayKey(event);
    event.stopImmediatePropagation();
  };
  for (const type of ["keydown", "keypress", "keyup"]) {
    window.addEventListener(type, isolateOverlayKey, true);
  }

  function startAnnotation(theme, sendEnabled) {
    if (activeSession) activeSession.teardown(false);
    if (theme) currentTheme = theme;

    let finished = false;
    let canSend = sendEnabled === true;

    const host = document.createElement("div");
    host.setAttribute(OVERLAY_ATTR, "");
    host.setAttribute("dir", "ltr");
    try {
      host.popover = "manual";
    } catch (_) {}
    host.style.cssText = `position:fixed;inset:0;width:auto;height:auto;margin:0;border:0;padding:0;overflow:visible;background:transparent;color:inherit;z-index:${Z_INDEX_OVERLAY};pointer-events:none`;
    applyThemeVars(host, currentTheme);

    const shadowRoot = host.attachShadow({ mode: "closed" });
    const themeSheet = new CSSStyleSheet();
    themeSheet.replaceSync(SHADOW_CSS);
    shadowRoot.adoptedStyleSheets = [themeSheet];

    const root = document.createElement("div");
    root.setAttribute(OVERLAY_ATTR, "");
    root.setAttribute("dir", "ltr");
    root.className = "yi-root";
    shadowRoot.appendChild(root);

    const cursorSheet = new CSSStyleSheet();
    cursorSheet.replaceSync(
      `[${OVERLAY_ATTR}]::backdrop { display:none !important; }
       html[data-yicode-annotation-tool] body, html[data-yicode-annotation-tool] body * { cursor: crosshair !important; }
       [${OVERLAY_ATTR}], [${OVERLAY_ATTR}] * { cursor: default !important; }`,
    );
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, cursorSheet];

    const hoverOutline = createBox(PRIMARY, PRIMARY_FILL);
    const marqueeBox = createBox(PRIMARY, PRIMARY_FILL);
    root.append(hoverOutline, marqueeBox);
    let hoverPoint = null;
    const clearHoverOutline = () => {
      hoverPoint = null;
      hoverOutline.style.display = "none";
    };

    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute(OVERLAY_ATTR, "");
    svg.setAttribute("width", "100%");
    svg.setAttribute("height", "100%");
    svg.style.cssText = `position:fixed;inset:0;overflow:visible;pointer-events:none;z-index:${CONTENT_LAYER_Z}`;
    root.appendChild(svg);

    const toolbar = document.createElement("div");
    toolbar.setAttribute(OVERLAY_ATTR, "");
    toolbar.className = "yi-toolbar";
    root.appendChild(toolbar);

    const editor = document.createElement("div");
    editor.setAttribute(OVERLAY_ATTR, "");
    editor.className = "yi-editor";
    root.appendChild(editor);

    const composerRow = document.createElement("div");
    composerRow.className = "yi-composer-row";

    const adjust = document.createElement("button");
    adjust.type = "button";
    adjust.className = "yi-btn yi-adjust-btn";
    adjust.title = "展开样式微调面板";
    adjust.setAttribute("aria-label", "展开样式微调面板");
    adjust.setAttribute("aria-expanded", "false");
    adjust.appendChild(
      createSvgIcon("0 0 20 20", 15, [
        "M4 5h12M4 10h12M4 15h12M7 3v4M13 8v4M9 13v4",
      ]),
    );
    composerRow.appendChild(adjust);

    const commentWrap = document.createElement("div");
    commentWrap.className = "yi-comment-wrap";
    const comment = document.createElement("textarea");
    comment.className = "yi-comment";
    comment.placeholder = "描述修改意见…";
    comment.setAttribute("dir", "auto");
    comment.rows = 1;
    commentWrap.appendChild(comment);
    composerRow.appendChild(commentWrap);

    const dragHandle = document.createElement("button");
    dragHandle.type = "button";
    dragHandle.className = "yi-drag-handle";
    dragHandle.textContent = "⠿";
    dragHandle.title = "拖动标注面板";
    composerRow.appendChild(dragHandle);

    const submit = document.createElement("button");
    submit.type = "button";
    submit.className = "yi-btn yi-submit-btn";
    submit.textContent = "带入";
    const updateSendHint = () => {
      submit.title = canSend
        ? "带入会话框（Enter），Ctrl+Enter 直接发送"
        : "带入会话框（Enter）";
    };
    updateSendHint();
    composerRow.appendChild(submit);
    editor.appendChild(composerRow);

    const stylePanel = document.createElement("div");
    stylePanel.className = "yi-style-panel";
    editor.appendChild(stylePanel);

    const selected = new Map();
    const regions = [];
    const strokes = [];
    const styleChanges = new Map();
    const toolButtons = new Map();

    const isPdf = document.contentType === "application/pdf";
    const inputLayer = isPdf ? document.createElement("div") : null;
    if (inputLayer) {
      inputLayer.setAttribute(INPUT_LAYER_ATTR, "");
      inputLayer.tabIndex = -1;
      inputLayer.style.cssText = `position:fixed;inset:0;z-index:${Z_INDEX_OVERLAY - 1};cursor:crosshair;outline:none`;
    }

    let tool = isPdf ? "marquee" : "select";
    let dragStart = null;
    let activeStroke = null;
    let pendingCapture = false;
    let editorExpanded = false;
    let editorWasShown = false;
    let editorPosition = null;
    let editorDrag = null;
    let editorLayoutFrame = null;

    const resizeComment = () => {
      const maxH = 96;
      comment.style.height = "auto";
      const nextH = Math.min(comment.scrollHeight, maxH);
      comment.style.height = `${nextH}px`;
      comment.style.overflowY = comment.scrollHeight > maxH ? "auto" : "hidden";
      queueEditorLayout();
    };
    comment.addEventListener("input", resizeComment);

    const updateSelectedVisual = (target) => {
      if (!target.element.isConnected) {
        target.outline.style.display = "none";
        target.label.style.display = "none";
        return;
      }
      target.rect = rectFromDomRect(target.element.getBoundingClientRect());
      const rect = visibleElementRect(target.element);
      positionBox(target.outline, rect);
      if (rect.width === 0 || rect.height === 0) {
        target.label.style.display = "none";
        return;
      }
      target.label.textContent = describeRawElement(target.element);
      target.label.style.display = "block";
      target.label.style.transform = `translate(${Math.max(4, rect.x)}px, ${Math.max(4, rect.y - 22)}px)`;
    };

    const longhandsOf = (property) => {
      const scratch = document.createElement("div").style;
      scratch.setProperty(property, "initial");
      return scratch.length > 0 ? Array.from(scratch) : [property];
    };

    const restoreBaseline = (target) => {
      if (target.baselineCssText === null) return;
      if (!(target.element instanceof HTMLElement || target.element instanceof SVGElement))
        return;
      const { style } = target.element;
      const baseline = document.createElement("div").style;
      baseline.cssText = target.baselineCssText;
      const edited = new Set(Array.from(target.editedProperties).flatMap(longhandsOf));
      for (const lh of edited) style.removeProperty(lh);
      for (const match of baseline.cssText.matchAll(/(?:^|;\s*)(-?-?[a-z][\w-]*):/gi)) {
        const prop = match[1] || "";
        const val = baseline.getPropertyValue(prop);
        if (!val || !longhandsOf(prop).some((lh) => edited.has(lh))) continue;
        style.setProperty(prop, val, baseline.getPropertyPriority(prop));
      }
    };

    const removeSelected = (target) => {
      restoreBaseline(target);
      selected.delete(target.element);
      target.outline.remove();
      target.label.remove();
      for (const [key, change] of styleChanges) {
        if (change.targetId === target.id) styleChanges.delete(key);
      }
    };

    const addSelected = (element) => {
      if (selected.has(element)) return;
      const target = {
        id: nextId("element"),
        element,
        outline: createBox(PRIMARY, PRIMARY_FILL),
        label: createLabel(),
        baselineCssText: null,
        editedProperties: new Set(),
        rect: rectFromDomRect(element.getBoundingClientRect()),
      };
      selected.set(element, target);
      root.append(target.outline, target.label);
      updateSelectedVisual(target);
      if (editorExpanded) {
        stylePanel.style.display = "grid";
        syncStyleControls();
      }
    };

    const toggleSelected = (element, additive) => {
      const existing = selected.get(element);
      if (existing) {
        removeSelected(existing);
      } else {
        if (!additive) {
          for (const t of Array.from(selected.values())) removeSelected(t);
        }
        addSelected(element);
      }
      updateStatus();
    };

    const setStyleForSelected = (property, value) => {
      for (const target of selected.values()) {
        if (!(target.element instanceof HTMLElement || target.element instanceof SVGElement))
          continue;
        if (target.baselineCssText === null) {
          target.baselineCssText = target.element.style.cssText;
        }
        target.editedProperties.add(property);
        const key = `${target.id}:${property}`;
        const prev =
          (styleChanges.get(key) && styleChanges.get(key).previousValue) ||
          getComputedStyle(target.element).getPropertyValue(property).trim();
        target.element.style.setProperty(property, value, "important");
        styleChanges.set(key, {
          targetId: target.id,
          selector: buildSelectorPath(target.element),
          property,
          previousValue: prev,
          value,
        });
        updateSelectedVisual(target);
      }
    };

    // Build T3 Code's 4 live style editor sections: Text, Colors, Borders, Sizing & Spacing
    const createStyleSection = () => {
      const sec = document.createElement("section");
      sec.className = "yi-style-section";
      return sec;
    };
    const createUnitControl = (input) => {
      const wrap = document.createElement("div");
      wrap.className = "yi-unit-wrap";
      const tag = document.createElement("span");
      tag.className = "yi-unit-tag";
      tag.textContent = input.dataset.unit || "";
      wrap.append(input, tag);
      return wrap;
    };
    const createUnitInput = (unit, placeholder = "0") => {
      const input = document.createElement("input");
      input.type = "number";
      input.placeholder = placeholder;
      input.className = "yi-ctrl";
      input.style.paddingRight = "28px";
      input.dataset.unit = unit;
      return input;
    };
    const createField = (labelText, input) => {
      const lbl = document.createElement("label");
      lbl.className = "yi-field";
      const sp = document.createElement("span");
      sp.textContent = labelText;
      if (!input.classList.contains("yi-ctrl")) input.className = "yi-ctrl";
      lbl.append(sp, input.dataset && input.dataset.unit ? createUnitControl(input) : input);
      return lbl;
    };

    const textSection = createStyleSection();
    const colorsSection = createStyleSection();
    const bordersSection = createStyleSection();
    const sizingSection = createStyleSection();
    stylePanel.append(textSection, colorsSection, bordersSection, sizingSection);

    const fontFamily = document.createElement("select");
    for (const v of ["inherit", "system-ui", "sans-serif", "serif", "monospace"]) {
      const opt = document.createElement("option");
      opt.value = v;
      opt.textContent = v;
      fontFamily.appendChild(opt);
    }
    fontFamily.addEventListener("change", () => setStyleForSelected("font-family", fontFamily.value));
    textSection.appendChild(createField("字体", fontFamily));

    const fontSize = createUnitInput("px", "16");
    fontSize.min = "1";
    fontSize.max = "300";
    fontSize.addEventListener("input", () => {
      if (fontSize.value) setStyleForSelected("font-size", `${fontSize.value}px`);
    });
    textSection.appendChild(createField("字号", fontSize));

    const fontWeight = document.createElement("select");
    for (const v of ["300", "400", "500", "600", "700", "800", "900"]) {
      const opt = document.createElement("option");
      opt.value = v;
      opt.textContent = v;
      fontWeight.appendChild(opt);
    }
    fontWeight.addEventListener("change", () => setStyleForSelected("font-weight", fontWeight.value));
    textSection.appendChild(createField("字重", fontWeight));

    const lineHeight = document.createElement("input");
    lineHeight.type = "text";
    lineHeight.placeholder = "normal / 1.4";
    lineHeight.addEventListener("change", () => {
      if (lineHeight.value.trim()) setStyleForSelected("line-height", lineHeight.value.trim());
    });
    textSection.appendChild(createField("行高", lineHeight));

    const createColorRow = (labelText, property, section) => {
      const row = document.createElement("label");
      row.className = "yi-field";
      const sp = document.createElement("span");
      sp.textContent = labelText;
      const box = document.createElement("div");
      box.className = "yi-color-box";
      const color = document.createElement("input");
      color.type = "color";
      color.className = "yi-color-swatch";
      const text = document.createElement("input");
      text.type = "text";
      text.className = "yi-color-text";
      color.addEventListener("input", () => {
        text.value = color.value;
        setStyleForSelected(property, color.value);
      });
      text.addEventListener("change", () => {
        const val = text.value.trim();
        if (!val) return;
        setStyleForSelected(property, val);
        if (/^#[0-9a-f]{6}$/i.test(val)) color.value = val;
      });
      box.append(color, text);
      row.append(sp, box);
      section.appendChild(row);
      return { color, text };
    };

    const textColor = createColorRow("文字颜色", "color", colorsSection);
    const bgColor = createColorRow("背景颜色", "background-color", colorsSection);

    const opacity = document.createElement("input");
    opacity.type = "range";
    opacity.min = "0";
    opacity.max = "1";
    opacity.step = "0.05";
    opacity.value = "1";
    opacity.style.accentColor = PRIMARY;
    opacity.addEventListener("input", () => setStyleForSelected("opacity", opacity.value));
    colorsSection.appendChild(createField("透明度", opacity));

    const radius = createUnitInput("px", "0");
    radius.min = "0";
    radius.max = "300";
    radius.addEventListener("input", () => {
      if (radius.value) setStyleForSelected("border-radius", `${radius.value}px`);
    });
    bordersSection.appendChild(createField("圆角", radius));

    const borderColor = createColorRow("边框颜色", "border-color", bordersSection);

    const borderWidth = createUnitInput("px", "0");
    borderWidth.min = "0";
    borderWidth.max = "100";
    borderWidth.addEventListener("input", () => {
      if (borderWidth.value) {
        setStyleForSelected("border-style", "solid");
        setStyleForSelected("border-width", `${borderWidth.value}px`);
      }
    });
    bordersSection.appendChild(createField("边框宽度", borderWidth));

    const dimWrap = document.createElement("div");
    dimWrap.className = "yi-dim-grid";
    const dimLabels = document.createElement("div");
    dimLabels.className = "yi-dim-labels";
    for (const t of ["宽度", "高度"]) {
      const s = document.createElement("span");
      s.textContent = t;
      dimLabels.appendChild(s);
    }
    const dimCtrls = document.createElement("div");
    dimCtrls.className = "yi-dim-ctrls";
    const widthInput = createUnitInput("px", "auto");
    const heightInput = createUnitInput("px", "auto");
    const aspectLock = document.createElement("button");
    aspectLock.type = "button";
    aspectLock.className = "yi-btn yi-aspect-btn is-locked";
    aspectLock.title = "锁定宽高比";
    dimCtrls.append(createUnitControl(widthInput), createUnitControl(heightInput), aspectLock);
    dimWrap.append(dimLabels, dimCtrls);
    sizingSection.appendChild(dimWrap);

    let aspectLocked = true;
    let aspectRatio = 1;
    const refreshAspectBtn = () => {
      aspectLock.replaceChildren(
        createSvgIcon("0 0 20 20", 13, [
          aspectLocked
            ? "M8 6.5 9.5 5A3.5 3.5 0 0 1 14.5 10l-1.5 1.5M12 13.5 10.5 15A3.5 3.5 0 0 1 5.5 10L7 8.5M7.5 12.5l5-5"
            : "m6 6 8 8M8 6.5 9.5 5A3.5 3.5 0 0 1 14 9M12 13.5 10.5 15A3.5 3.5 0 0 1 6 11",
        ]),
      );
      aspectLock.classList.toggle("is-locked", aspectLocked);
      aspectLock.setAttribute("aria-pressed", String(aspectLocked));
    };
    aspectLock.addEventListener("click", () => {
      aspectLocked = !aspectLocked;
      refreshAspectBtn();
    });
    widthInput.addEventListener("input", () => {
      const w = Number(widthInput.value);
      if (!Number.isFinite(w) || w <= 0) return;
      setStyleForSelected("width", `${w}px`);
      if (aspectLocked && aspectRatio > 0) {
        const h = Math.max(1, Math.round(w / aspectRatio));
        heightInput.value = String(h);
        setStyleForSelected("height", `${h}px`);
      }
    });
    heightInput.addEventListener("input", () => {
      const h = Number(heightInput.value);
      if (!Number.isFinite(h) || h <= 0) return;
      setStyleForSelected("height", `${h}px`);
      if (aspectLocked && aspectRatio > 0) {
        const w = Math.max(1, Math.round(h * aspectRatio));
        widthInput.value = String(w);
        setStyleForSelected("width", `${w}px`);
      }
    });
    refreshAspectBtn();

    const addSpacingField = (label, prop, ph) => {
      const input = document.createElement("input");
      input.type = "text";
      input.placeholder = ph;
      input.addEventListener("change", () => {
        if (input.value.trim()) setStyleForSelected(prop, input.value.trim());
      });
      sizingSection.appendChild(createField(label, input));
      return input;
    };
    const paddingInput = addSpacingField("内边距", "padding", "0 0 0 0");
    const marginInput = addSpacingField("外边距", "margin", "0 0 0 0");
    const gapInput = addSpacingField("间距", "gap", "0px");

    const syncStyleControls = () => {
      const first = selected.values().next().value;
      if (!first) return;
      const cs = getComputedStyle(first.element);
      const rect = first.element.getBoundingClientRect();
      aspectRatio = rect.height > 0 ? rect.width / rect.height : 1;
      widthInput.value = String(Math.round(rect.width));
      heightInput.value = String(Math.round(rect.height));
      fontSize.value = String(Math.round(Number.parseFloat(cs.fontSize) || 16));
      fontWeight.value = /^[0-9]+$/.test(cs.fontWeight) ? cs.fontWeight : "400";
      lineHeight.value = cs.lineHeight;
      fontFamily.value = Array.from(fontFamily.options).some((o) => o.value === cs.fontFamily)
        ? cs.fontFamily
        : "inherit";
      textColor.text.value = cs.color;
      const tcHex = rgbToHex(cs.color);
      if (tcHex) textColor.color.value = tcHex;
      bgColor.text.value = cs.backgroundColor;
      const bgHex = rgbToHex(cs.backgroundColor);
      if (bgHex) bgColor.color.value = bgHex;
      borderColor.text.value = cs.borderColor;
      const bcHex = rgbToHex(cs.borderColor);
      if (bcHex) borderColor.color.value = bcHex;
      opacity.value = cs.opacity;
      radius.value = String(Math.round(Number.parseFloat(cs.borderRadius) || 0));
      borderWidth.value = String(Math.round(Number.parseFloat(cs.borderWidth) || 0));
      paddingInput.value = cs.padding;
      marginInput.value = cs.margin;
      gapInput.value = cs.gap === "normal" ? "0px" : cs.gap;
    };

    // Exact T3 Code 4-tool floating bar: Select (V), Region (R), Draw (D), Erase (E)
    const toolDefs = [
      ["select", "吸附", "V", "吸附选取元素 (V) · 按住 Shift 多选"],
      ["marquee", "框选", "R", "框选区域或批量吸附元素 (R) · 按住 Alt 仅框选区域"],
      ["draw", "涂鸦", "D", "自由涂鸦标注 (D)"],
      ["erase", "擦除", "E", "点击擦除选中的元素、区域或涂鸦 (E)"],
    ];
    for (const [id, label, kbd, title] of toolDefs) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "yi-btn yi-tool-btn";
      btn.title = title;
      const txt = document.createElement("span");
      txt.textContent = label;
      const key = document.createElement("span");
      key.className = "yi-tool-kbd";
      key.textContent = kbd;
      btn.append(txt, key);
      btn.addEventListener("click", () => {
        tool = id;
        refreshToolButtons();
      });
      toolButtons.set(id, btn);
      toolbar.appendChild(btn);
    }

    const sep = document.createElement("div");
    sep.className = "yi-toolbar-sep";
    toolbar.appendChild(sep);

    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "yi-btn yi-close-btn";
    closeBtn.title = "退出标注 (Esc)";
    closeBtn.setAttribute("aria-label", "退出标注");
    closeBtn.appendChild(createSvgIcon("0 0 24 24", 14, ["m18 6-12 12", "m6 6 12 12"]));
    closeBtn.addEventListener("click", () => teardown(true));
    toolbar.appendChild(closeBtn);

    const refreshToolButtons = () => {
      for (const [candidate, btn] of toolButtons) {
        btn.classList.toggle("is-active", candidate === tool);
      }
      if (tool !== "select") clearHoverOutline();
      if (tool !== "marquee") marqueeBox.style.display = "none";
      document.documentElement.setAttribute("data-yicode-annotation-tool", tool);
    };

    const clampEditorPosition = (left, top) => {
      const margin = 8;
      const rect = editor.getBoundingClientRect();
      return {
        left: Math.min(Math.max(margin, left), Math.max(margin, window.innerWidth - rect.width - margin)),
        top: Math.min(Math.max(margin, top), Math.max(margin, window.innerHeight - rect.height - margin)),
      };
    };

    const applyEditorPosition = (pos) => {
      const clamped = clampEditorPosition(pos.left, pos.top);
      editor.style.left = `${clamped.left}px`;
      editor.style.top = `${clamped.top}px`;
      editor.style.right = "auto";
      editor.style.bottom = "auto";
      if (editorExpanded) editorPosition = clamped;
    };

    const getAnnotationBounds = () =>
      unionRects(
        [
          ...Array.from(selected.values(), (t) => visibleElementRect(t.element)).filter(
            (r) => r.width > 0 && r.height > 0,
          ),
          ...regions.map((r) => r.rect),
          ...strokes.map((s) => s.bounds),
        ],
        0,
      );

    const positionCompactEditor = () => {
      const bounds = getAnnotationBounds();
      if (!bounds) return;
      const er = editor.getBoundingClientRect();
      const gap = 8;
      const candidates = [
        { left: bounds.x + bounds.width + gap, top: bounds.y },
        { left: bounds.x - er.width - gap, top: bounds.y },
        { left: bounds.x + bounds.width - er.width, top: bounds.y + bounds.height + gap },
        { left: bounds.x + bounds.width - er.width, top: bounds.y - er.height - gap },
      ];
      const overflow = (p) =>
        Math.max(0, -p.left) +
        Math.max(0, -p.top) +
        Math.max(0, p.left + er.width - window.innerWidth) +
        Math.max(0, p.top + er.height - window.innerHeight);
      const best = candidates.reduce((cur, cand) => (overflow(cand) < overflow(cur) ? cand : cur));
      applyEditorPosition(best);
    };

    function queueEditorLayout() {
      if (editorLayoutFrame !== null) window.cancelAnimationFrame(editorLayoutFrame);
      editorLayoutFrame = window.requestAnimationFrame(() => {
        editorLayoutFrame = null;
        if (editor.style.display === "none") return;
        if (editorExpanded && editorPosition) applyEditorPosition(editorPosition);
        else positionCompactEditor();
      });
    }

    const updateStatus = () => {
      const hasTargets = selected.size > 0 || regions.length > 0 || strokes.length > 0;
      editor.style.display = hasTargets ? "flex" : "none";
      submit.disabled = !hasTargets || pendingCapture;
      adjust.disabled = selected.size === 0;
      if (selected.size === 0 && editorExpanded) {
        editorExpanded = false;
        editorPosition = null;
        dragHandle.style.display = "none";
        adjust.setAttribute("aria-expanded", "false");
      }
      stylePanel.style.display = editorExpanded && selected.size > 0 ? "grid" : "none";
      queueEditorLayout();
      if (hasTargets && !editorWasShown) {
        editorWasShown = true;
        window.setTimeout(() => comment.focus({ preventScroll: true }), 0);
      } else if (!hasTargets) {
        editorWasShown = false;
      }
    };

    adjust.addEventListener("click", () => {
      if (selected.size === 0) return;
      if (!editorExpanded) {
        const rect = editor.getBoundingClientRect();
        editorExpanded = true;
        editorPosition = { left: rect.left, top: rect.top };
        stylePanel.style.display = "grid";
        dragHandle.style.display = "block";
        adjust.setAttribute("aria-expanded", "true");
        adjust.title = "收起样式微调面板";
        syncStyleControls();
      } else {
        editorExpanded = false;
        editorPosition = null;
        stylePanel.style.display = "none";
        dragHandle.style.display = "none";
        adjust.setAttribute("aria-expanded", "false");
        adjust.title = "展开样式微调面板";
      }
      queueEditorLayout();
    });

    const onEditorPointerDown = (e) => {
      if (e.button !== 0 || !editorExpanded) return;
      const rect = editor.getBoundingClientRect();
      editorDrag = {
        pointerId: e.pointerId,
        offsetX: e.clientX - rect.left,
        offsetY: e.clientY - rect.top,
      };
      dragHandle.setPointerCapture(e.pointerId);
      dragHandle.style.cursor = "grabbing";
      e.preventDefault();
      e.stopPropagation();
    };
    const onEditorPointerMove = (e) => {
      if (!editorDrag || editorDrag.pointerId !== e.pointerId) return;
      applyEditorPosition({
        left: e.clientX - editorDrag.offsetX,
        top: e.clientY - editorDrag.offsetY,
      });
      e.preventDefault();
      e.stopPropagation();
    };
    const onEditorPointerUp = (e) => {
      if (!editorDrag || editorDrag.pointerId !== e.pointerId) return;
      editorDrag = null;
      dragHandle.style.cursor = "grab";
      if (dragHandle.hasPointerCapture(e.pointerId)) {
        dragHandle.releasePointerCapture(e.pointerId);
      }
      e.preventDefault();
      e.stopPropagation();
    };
    dragHandle.addEventListener("pointerdown", onEditorPointerDown);
    dragHandle.addEventListener("pointermove", onEditorPointerMove);
    dragHandle.addEventListener("pointerup", onEditorPointerUp);
    dragHandle.addEventListener("pointercancel", onEditorPointerUp);

    const paintHoverOutline = () => {
      if (hoverPoint === null) return;
      const target = pickFromPoint(hoverPoint.x, hoverPoint.y);
      if (target) positionBox(hoverOutline, visibleElementRect(target));
      else hoverOutline.style.display = "none";
    };
    const repaint = () => {
      for (const t of selected.values()) updateSelectedVisual(t);
      paintHoverOutline();
      queueEditorLayout();
    };
    const onScroll = () => {
      for (const t of selected.values()) {
        if (!t.element.isConnected) t.rect = { x: 0, y: 0, width: 0, height: 0 };
      }
      repaint();
    };
    const rootResizeObserver = new ResizeObserver(repaint);

    const removeTargetAtPoint = (x, y) => {
      for (const t of Array.from(selected.values()).reverse()) {
        const r = t.element.getBoundingClientRect();
        if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) {
          removeSelected(t);
          updateStatus();
          return true;
        }
      }
      const rIdx = regions.findIndex(
        (reg) =>
          x >= reg.rect.x &&
          x <= reg.rect.x + reg.rect.width &&
          y >= reg.rect.y &&
          y <= reg.rect.y + reg.rect.height,
      );
      if (rIdx >= 0) {
        const [removed] = regions.splice(rIdx, 1);
        const node = root.querySelector(`[data-region-id="${removed.id}"]`);
        if (node) node.remove();
        updateStatus();
        return true;
      }
      const sIdx = strokes.findIndex(
        (st) =>
          x >= st.bounds.x &&
          x <= st.bounds.x + st.bounds.width &&
          y >= st.bounds.y &&
          y <= st.bounds.y + st.bounds.height,
      );
      if (sIdx >= 0) {
        const [removed] = strokes.splice(sIdx, 1);
        const node = svg.querySelector(`[data-stroke-id="${removed.id}"]`);
        if (node) node.remove();
        updateStatus();
        return true;
      }
      return false;
    };

    const selectElementsInRect = (rect) => {
      const candidates = Array.from(document.querySelectorAll("body *"))
        .filter((el) => !isAnnotationNode(el))
        .map((el) => ({ el, rect: el.getBoundingClientRect() }))
        .filter(({ rect: c }) => {
          if (c.width < 2 || c.height < 2) return false;
          return !(
            c.right < rect.x ||
            c.left > rect.x + rect.width ||
            c.bottom < rect.y ||
            c.top > rect.y + rect.height
          );
        })
        .filter(({ el, rect: c }) => {
          const cx = c.left + c.width / 2;
          const cy = c.top + c.height / 2;
          return (
            cx >= rect.x &&
            cx <= rect.x + rect.width &&
            cy >= rect.y &&
            cy <= rect.y + rect.height &&
            (el.children.length === 0 ||
              el instanceof HTMLButtonElement ||
              el instanceof HTMLAnchorElement ||
              el.getAttribute("role") === "button")
          );
        })
        .sort((a, b) => a.rect.width * a.rect.height - b.rect.width * b.rect.height)
        .slice(0, MAX_MARQUEE_ELEMENTS);
      for (const c of candidates) addSelected(c.el);
      return candidates.length;
    };

    const onPointerMove = (e) => {
      if (isAnnotationNode(e.target)) {
        clearHoverOutline();
        return;
      }
      if (tool === "select" && dragStart === null) {
        hoverPoint = { x: e.clientX, y: e.clientY };
        paintHoverOutline();
        return;
      }
      clearHoverOutline();
      if (tool === "marquee" && dragStart) {
        positionBox(marqueeBox, normalizeRect(dragStart.x, dragStart.y, e.clientX, e.clientY));
        return;
      }
      if (tool === "draw" && activeStroke) {
        const closedPath = addStrokePoint(activeStroke.geometry, { x: e.clientX, y: e.clientY });
        activeStroke.target.bounds = strokeBounds(activeStroke.geometry, activeStroke.target.width);
        if (closedPath !== null) {
          activeStroke.path.setAttribute("d", closedPath);
          activeStroke.path = activeStroke.group.appendChild(
            document.createElementNS("http://www.w3.org/2000/svg", "path"),
          );
        }
        activeStroke.path.setAttribute("d", openStrokePath(activeStroke.geometry));
      }
    };

    const onPointerDown = (e) => {
      if (e.button !== 0 || isAnnotationNode(e.target)) return;
      e.preventDefault();
      e.stopPropagation();
      if (tool === "select") {
        const target = pickFromPoint(e.clientX, e.clientY);
        if (target) toggleSelected(target, e.shiftKey);
        return;
      }
      if (tool === "erase") {
        removeTargetAtPoint(e.clientX, e.clientY);
        return;
      }
      dragStart = { x: e.clientX, y: e.clientY };
      if (tool === "draw") {
        const geometry = startStroke(dragStart);
        const strokeColor = (currentTheme && currentTheme.primary) || "#7c6ef6";
        const stroke = {
          id: nextId("stroke"),
          color: strokeColor,
          width: 4,
          points: geometry.points,
          bounds: { x: dragStart.x, y: dragStart.y, width: 1, height: 1 },
        };
        const group = document.createElementNS("http://www.w3.org/2000/svg", "g");
        group.setAttribute(OVERLAY_ATTR, "");
        group.setAttribute("data-stroke-id", stroke.id);
        group.setAttribute("fill", "none");
        group.setAttribute("stroke", stroke.color);
        group.setAttribute("stroke-width", String(stroke.width));
        group.setAttribute("stroke-linecap", "round");
        group.setAttribute("stroke-linejoin", "round");
        const path = group.appendChild(
          document.createElementNS("http://www.w3.org/2000/svg", "path"),
        );
        svg.appendChild(group);
        activeStroke = { target: stroke, geometry, group, path };
      }
    };

    const onPointerUp = (e) => {
      if (!dragStart) return;
      e.preventDefault();
      e.stopPropagation();
      if (tool === "marquee") {
        const rect = normalizeRect(dragStart.x, dragStart.y, e.clientX, e.clientY);
        marqueeBox.style.display = "none";
        if (isUsableRect(rect)) {
          const found = e.altKey ? 0 : selectElementsInRect(rect);
          if (found === 0) {
            const region = { id: nextId("region"), rect };
            regions.push(region);
            const regionBox = createBox(PRIMARY, REGION_FILL);
            regionBox.setAttribute("data-region-id", region.id);
            positionBox(regionBox, rect);
            root.appendChild(regionBox);
          }
        }
      } else if (tool === "draw" && activeStroke) {
        if (activeStroke.target.points.length > 1) strokes.push(activeStroke.target);
        else activeStroke.group.remove();
        activeStroke = null;
      }
      dragStart = null;
      updateStatus();
    };

    const onClick = (e) => {
      if (isAnnotationNode(e.target)) return;
      e.preventDefault();
      e.stopPropagation();
    };

    const stopAtOverlay = (e) => e.stopPropagation();
    const onFocusOutToOverlay = (e) => {
      if (e.relatedTarget instanceof Element && isAnnotationNode(e.relatedTarget)) {
        e.stopPropagation();
      }
    };

    const openedModals = [];
    const raiseOverlay = () => {
      const focused = shadowRoot.activeElement;
      const modalList = Array.from(document.querySelectorAll("dialog:modal"));
      const parent =
        (document.activeElement && document.activeElement.closest("dialog:modal")) ||
        openedModals.slice().reverse().find((d) => d.matches(":modal")) ||
        modalList[modalList.length - 1] ||
        document.documentElement;
      if (host.parentElement !== parent) parent.appendChild(host);
      try {
        if (host.matches(":popover-open")) host.hidePopover();
        host.showPopover();
      } catch (_) {}
      if (focused instanceof HTMLElement && !focused.matches(":focus")) {
        focused.focus({ preventScroll: true });
      }
    };
    const onPageToggle = (e) => {
      if (e.target === host) return;
      if (e.target instanceof HTMLDialogElement) {
        const idx = openedModals.indexOf(e.target);
        if (idx !== -1) openedModals.splice(idx, 1);
        if (e.target.matches(":modal")) openedModals.push(e.target);
      }
      raiseOverlay();
    };
    const detachObserver = new MutationObserver(() => {
      try {
        if (!host.isConnected || (typeof host.showPopover === "function" && !host.matches(":popover-open"))) {
          raiseOverlay();
        }
      } catch (_) {}
    });

    const onPointerOut = (e) => {
      if (e.relatedTarget === null) clearHoverOutline();
    };
    const onWindowBlur = () => clearHoverOutline();

    const restoreStyles = () => {
      for (const t of selected.values()) restoreBaseline(t);
    };

    const teardown = (notifyHost) => {
      if (finished) return;
      finished = true;
      rootResizeObserver.disconnect();
      restoreStyles();
      window.removeEventListener("pointermove", onPointerMove, true);
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("pointerup", onPointerUp, true);
      window.removeEventListener("pointerout", onPointerOut, true);
      window.removeEventListener("click", onClick, true);
      window.removeEventListener("blur", onWindowBlur);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", repaint);
      dragHandle.removeEventListener("pointerdown", onEditorPointerDown);
      dragHandle.removeEventListener("pointermove", onEditorPointerMove);
      dragHandle.removeEventListener("pointerup", onEditorPointerUp);
      dragHandle.removeEventListener("pointercancel", onEditorPointerUp);
      for (const type of PAGE_ISOLATED_EVENTS) host.removeEventListener(type, stopAtOverlay);
      window.removeEventListener("toggle", onPageToggle, true);
      detachObserver.disconnect();
      document.documentElement.removeEventListener("focusout", onFocusOutToOverlay);
      if (editorLayoutFrame !== null) window.cancelAnimationFrame(editorLayoutFrame);
      document.documentElement.removeAttribute("data-yicode-annotation-tool");
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter((s) => s !== cursorSheet);
      if (inputLayer) inputLayer.remove();
      host.remove();
      activeSession = null;
      if (notifyHost) {
        postToHost({ type: "yi_code_annotation", action: "cancel" });
      }
    };

    const onKeyDown = (e) => {
      if (e.key === "Escape" && !e.isComposing) {
        e.preventDefault();
        e.stopPropagation();
        teardown(true);
        return;
      }
      if (shadowRoot.activeElement && shadowRoot.activeElement.matches("input, textarea, select")) {
        return;
      }
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      const k = (e.key || "").toLowerCase();
      if (k === "v") tool = "select";
      else if (k === "r") tool = "marquee";
      else if (k === "d") tool = "draw";
      else if (k === "e") tool = "erase";
      else return;
      e.preventDefault();
      e.stopPropagation();
      refreshToolButtons();
    };

    const submitAnnotation = (submission) => {
      if (submission === "send" && !canSend) return;
      if (pendingCapture || (selected.size === 0 && regions.length === 0 && strokes.length === 0))
        return;
      pendingCapture = true;
      submit.disabled = true;
      submit.textContent = "截图中…";

      const submittedComment = comment.value.trim();
      const elements = Array.from(selected.values()).map((t) => {
        const meta = captureElementMetadata(t.element);
        const rect = t.element.isConnected
          ? rectFromDomRect(t.element.getBoundingClientRect())
          : t.rect;
        return {
          id: t.id,
          tagName: meta.tagName,
          selector: meta.selector,
          text: meta.text,
          htmlPreview: meta.htmlPreview,
          styles: meta.styles,
          rect,
        };
      });
      const submittedRegions = regions.map((r) => ({ id: r.id, rect: r.rect }));
      const submittedStrokes = strokes.map((s) => ({
        id: s.id,
        color: s.color,
        width: s.width,
        pointCount: s.points.length,
        bounds: s.bounds,
      }));
      const submittedStyleChanges = Array.from(styleChanges.values());

      // Hide toolbar, editor, and hover outline while keeping target outlines/regions/strokes
      // visible so the captured screenshot shows the user's exact annotations.
      editor.style.display = "none";
      toolbar.style.display = "none";
      clearHoverOutline();

      const targetRects = [
        ...elements.map((el) => el.rect),
        ...submittedRegions.map((r) => r.rect),
        ...submittedStrokes.map((s) => s.bounds),
      ];
      const screenshotRect = unionRects(targetRects, 20);
      const payload = {
        pageUrl: location.href,
        pageTitle: (document.title || "").trim(),
        comment: submittedComment,
        elements,
        regions: submittedRegions,
        strokes: submittedStrokes,
        styleChanges: submittedStyleChanges,
      };

      // Wait two animation frames so WebView2's compositor commits the frame without chrome.
      window.requestAnimationFrame(() => {
        window.requestAnimationFrame(() => {
          if (finished) return;
          postToHost({
            type: "yi_code_annotation",
            action: "submit",
            payload,
            screenshotRect,
            targetRects,
            submission: submission === "send" && !canSend ? "attach" : submission,
            devicePixelRatio: window.devicePixelRatio || 1,
            viewportWidth: window.innerWidth || document.documentElement.clientWidth || 0,
            viewportHeight: window.innerHeight || document.documentElement.clientHeight || 0,
          });
        });
      });
    };

    submit.addEventListener("click", (e) => {
      if (e.isTrusted) submitAnnotation("attach");
    });

    const handleOverlayKey = (e) => {
      if (e.type !== "keydown") return;
      onKeyDown(e);
      if (e.cancelBubble) return;
      if (
        shadowRoot.activeElement === comment &&
        e.isTrusted &&
        e.key === "Enter" &&
        !e.shiftKey &&
        !e.isComposing
      ) {
        const submission = e.metaKey || e.ctrlKey ? (canSend ? "send" : null) : "attach";
        if (!submission) return;
        e.preventDefault();
        submitAnnotation(submission);
      }
    };

    window.addEventListener("pointermove", onPointerMove, { capture: true, passive: false });
    window.addEventListener("pointerdown", onPointerDown, { capture: true, passive: false });
    window.addEventListener("pointerup", onPointerUp, { capture: true, passive: false });
    window.addEventListener("pointerout", onPointerOut, { capture: true, passive: true });
    window.addEventListener("click", onClick, { capture: true, passive: false });
    window.addEventListener("blur", onWindowBlur);
    window.addEventListener("keydown", onKeyDown, { capture: true });
    window.addEventListener("scroll", onScroll, { capture: true, passive: true });
    window.addEventListener("resize", repaint, { passive: true });
    for (const type of PAGE_ISOLATED_EVENTS) {
      host.addEventListener(type, stopAtOverlay, { passive: true });
    }
    document.documentElement.addEventListener("focusout", onFocusOutToOverlay);
    if (inputLayer) {
      document.documentElement.appendChild(inputLayer);
      inputLayer.focus({ preventScroll: true });
    }
    raiseOverlay();
    window.addEventListener("toggle", onPageToggle, true);
    detachObserver.observe(document.documentElement, { childList: true, subtree: true });
    rootResizeObserver.observe(document.documentElement);
    refreshToolButtons();
    updateStatus();

    const restoreAfterError = () => {
      if (finished) return;
      pendingCapture = false;
      toolbar.style.display = "flex";
      submit.textContent = "带入";
      updateStatus();
      comment.focus({ preventScroll: true });
    };

    activeSession = {
      teardown,
      restoreAfterError,
      applyTheme: (nextTheme) => {
        currentTheme = nextTheme;
        applyThemeVars(host, nextTheme);
      },
      setSendEnabled: (enabled) => {
        canSend = enabled === true;
        updateSendHint();
      },
      handleOverlayKey,
    };
  }

  window.__yiCodeAnnotation = {
    start: startAnnotation,
    applyTheme: (theme) => {
      if (theme) currentTheme = theme;
      if (activeSession) activeSession.applyTheme(theme);
    },
    setSendEnabled: (enabled) => {
      if (activeSession) activeSession.setSendEnabled(enabled);
    },
    teardown: (notifyHost) => {
      if (activeSession) activeSession.teardown(notifyHost === true);
    },
    restoreAfterError: () => {
      if (activeSession) activeSession.restoreAfterError();
    },
  };
})();
