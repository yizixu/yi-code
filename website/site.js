/* =========================================================
   yi-code Conceptual Website
   WebGL Prism Flow · 3D Parallax · Theme-Matched Shots · Bilingual i18n
   ========================================================= */

const byId = id => document.getElementById(id);
const root = document.documentElement;
const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)');

(() => {
  let theme = 'dark';
  let lang = 'zh';
  try {
    const savedTheme = localStorage.getItem('yi-theme');
    if (savedTheme === 'light' || savedTheme === 'dark') {
      theme = savedTheme;
    } else if (window.matchMedia && window.matchMedia('(prefers-color-scheme: light)').matches) {
      theme = 'light';
    }
    const savedLang = localStorage.getItem('yi-lang');
    if (savedLang === 'en' || savedLang === 'zh') {
      lang = savedLang;
    } else if (navigator.language && !/^zh\b/i.test(navigator.language)) {
      lang = 'en';
    }
  } catch {
    // Ignore storage errors
  }
  root.dataset.theme = theme;
  root.style.colorScheme = theme;
  root.dataset.lang = lang;
  root.lang = lang === 'en' ? 'en' : 'zh-CN';
})();

/* =========================================================
   1. Bilingual Dictionary (zh / en) — Crisp & Complete
   ========================================================= */
const I18N = {
  zh: {
    pageTitle: 'yi-code · 本地多智能体工程工作台',
    skip: '跳至主要内容',
    'nav.stage': '界面预览',
    'nav.caps': '核心能力',
    'nav.engine': '引擎与多端',
    'nav.download': '下载',
    'nav.cta': '获取安装包',
    'hero.pill': '原生双端发行版 · Windows & macOS',
    'hero.title': '让本地智能体，<br>像团队一样并行开发。',
    'hero.sub': '基于 Rust 与 GPUI 原生构建。直连本机官方 CLI / ACP，复用自有账号配额，零第三方中转。',
    'hero.winBtn': '下载 Windows 版',
    'hero.macBtn': '下载 macOS 版',
    'hero.mux': '共享进程多路复用 · 实时 tok/s 速率监测 · Apache-2.0 开源',
    'orb.mux': '协助会话 · 独立挂载扩展',
    'orb.e2ee': '会话轮询 · 零遗漏通知',
    'stage.zoom': '放大原图',
    'stage.tag': 'GPUI 原生渲染 · 点击放大',
    'shot.0.tab': '差异审查',
    'shot.1.tab': 'Bot 与群聊',
    'shot.2.tab': '协助会话',
    'shot.3.tab': '源码直览',
    'caps.eyebrow': '核心工程能力',
    'caps.title': '从派发分工到代码审查，<br>每个环节都为并行而生。',
    'caps.0.title': '协助会话与异步收批',
    'caps.0.desc': '主会话派单自动生成独立协助会话，对话内原位展示实时状态卡片；右侧协作面板可随时查看过程、插话引导或审批，完成后自动归档回传。',
    'caps.1.kbd': 'Bot · @讨论',
    'caps.1.tag': '@讨论 / @全体',
    'caps.1.title': '全局 Bot 与多模型群聊',
    'caps.1.desc': '定制潮玩像素头像、专属人设、默认模型与跨项目 Bot 记忆；支持一键单跑、定时触发，或带图文附件组建异构模型圆桌群聊。',
    'caps.2.kbd': '/skill · 扩展',
    'caps.2.title': '会话级挂载 MCP · Skill · Tool',
    'caps.2.desc': '任意普通或协助会话均可单独勾选挂载 MCP 服务、SKILL.md 技能与工作台工具组，按需隔离不污染全局上下文。',
    'caps.3.title': '会话轮询与零遗漏通知',
    'caps.3.desc': '后台持续轮询运行中、待审批、待回答会话与 @我 提醒；在途通知落盘持久化，配合收件箱与桌面提醒绝不漏接。',
    'caps.4.title': 'Git 工作树隔离审查',
    'caps.4.desc': '每个需求绑定独立 Git Worktree 零冲突并行，同屏逐行对比暂存差异，事务级钩子防止误提交。',
    'caps.5.title': '可编辑系统流程图',
    'caps.5.desc': '本地扫描或通过 yi flow 命令读写正交系统流程图与体检热力图，拖拽编辑节点后直接交回 AI 按模块落地。',
    'caps.6.title': '网页框选与原生终端',
    'caps.6.desc': '内置浏览器支持吸附 DOM 元素与框选涂鸦一键带入对话；Ghostty VT 驱动低延迟原生终端。',
    'caps.7.kbd': '@ · 记忆',
    'caps.7.title': '13 类 @ 引用与三层记忆',
    'caps.7.desc': '键入 @ 精准挂载文件、差异、会话、消息与模型；全局、项目、Bot 三层记忆按归属沉淀长期规范。',
    'engine.eyebrow': '独立引擎 · 端到端加密同步',
    'engine.title': '关窗不断线，<br>跨电脑与手机实时接力。',
    'engine.desc': '零 GUI 依赖的 yi-engine 独立托管全部会话、轮询队列与 Cron 调度。通过 Noise_IK 端到端加密中继，多台电脑与手机网页可随时安全接管并跨机派单。',
    'engine.li0.t': '无窗口常驻与共享多路复用',
    'engine.li0.d': '单实例复用各供应商运行时，自动持久化模型与思考档位，实时计量流式 tok/s 生成速率。',
    'engine.li1.t': '持久化会话轮询与零遗漏通知',
    'engine.li1.d': '关窗或断线期间的完成回执、审批请求与 @我 提醒全程落盘保留，重连即刻追平置顶。',
    'engine.li2.t': '多机协同与手机扫码续聊',
    'engine.li2.d': '120 秒一次性二维码配对 <a href="https://mobile.yicode.dev" target="_blank" rel="noopener noreferrer">mobile.yicode.dev</a> 或自托管中继，手机端同步支持群聊、流程图、扩展挂载与跨机派单。',
    'cli.tab.batch': '协助会话',
    'cli.tab.mount': 'Bot 与挂载',
    'cli.tab.sync': '多机同步',
    'cli.tab.headless': '无窗口引擎',
    'rel.eyebrow': '官方 Ed25519 签名发行',
    'rel.title': '即刻下载，开始本地开发。',
    'rel.ch.stable': '正式版',
    'rel.ch.beta': '预览版',
    'rel.verified': 'Ed25519 签名 · SHA-256 校验',
    'rel.verifiedBeta': '预览渠道 · Ed25519 签名校验',
    'rel.verifiedStable': '正式渠道 · Ed25519 签名校验',
    'rel.notesHeading': '版本更新日志',
    'rel.loading': '正在读取签名发行清单…',
    'rel.unavailable': '暂未获取到该渠道发行清单，请稍后刷新重试。',
    'rel.zip': '下载免安装 ZIP 更新包',
    'rel.macHint': '首次打开如遇拦截，请在「系统设置 → 隐私与安全性」中放行。',
    'rel.winDlVer': '下载 Windows 版 v{v}',
    'rel.macDlVer': '下载 macOS 版 v{v}',
    'rel.previewSuffix': ' 预览版',
    'rel.heroPillVer': 'v{v}{s} 已上线 · Windows & macOS',
    'footer.tagline': '本地多智能体工程工作台',
    'footer.mobile': '手机工作台',
    'footer.top': '顶部 ↑',
    'common.copy': '复制',
    'common.copied': '已复制',
    'common.copyFail': '失败',
    'common.close': '关闭',
  },
  en: {
    pageTitle: 'yi-code · Native Multi-Agent Engineering Workbench',
    skip: 'Skip to main content',
    'nav.stage': 'Preview',
    'nav.caps': 'Capabilities',
    'nav.engine': 'Engine & Sync',
    'nav.download': 'Download',
    'nav.cta': 'Get yi-code',
    'hero.pill': 'Native Builds · Windows & macOS',
    'hero.title': 'Local Coding Agents,<br>Working as One Team.',
    'hero.sub': 'Built natively with Rust & GPUI. Drives your local official CLIs directly—your accounts, your quotas, zero middleman proxy.',
    'hero.winBtn': 'Download for Windows',
    'hero.macBtn': 'Download for macOS',
    'hero.mux': 'Shared Process Multiplexer · Live tok/s Telemetry · Apache-2.0',
    'orb.mux': 'Helper Sessions · Scoped Mounts',
    'orb.e2ee': 'Session Polling · Zero-Miss Alerts',
    'stage.zoom': 'Inspect Full-Res',
    'stage.tag': 'Native GPUI Render · Click to Zoom',
    'shot.0.tab': 'Diff Review',
    'shot.1.tab': 'Bots & Group',
    'shot.2.tab': 'Helper Sessions',
    'shot.3.tab': 'Code Preview',
    'caps.eyebrow': 'Core Capabilities',
    'caps.title': 'From Delegation to Code Review,<br>Built End-to-End for Parallel Work.',
    'caps.0.title': 'Helper Sessions & Batch',
    'caps.0.desc': 'Delegated tasks spin up interactive Helper Sessions with inline status cards; inspect, steer, or approve in the Collab panel before auto-archiving.',
    'caps.1.kbd': 'Bot · @discuss',
    'caps.1.tag': '@discuss / @all',
    'caps.1.title': 'Global Bots & Roundtable',
    'caps.1.desc': 'Customize pixel avatars, persona, default model, and cross-project Bot memory—run solo, on Cron, or in media-rich multi-model roundtables.',
    'caps.2.kbd': '/skill · Mount',
    'caps.2.title': 'Per-Session MCP, Skill & Tool',
    'caps.2.desc': 'Mount MCP servers, SKILL.md skills, and workbench tool groups independently on any regular or helper session without polluting global context.',
    'caps.3.title': 'Session Polling & Zero-Miss Alerts',
    'caps.3.desc': 'Continuously polls running, approval, question, and @me states with disk-persisted queues, inbox alerts, and Ctrl+J instant jump.',
    'caps.4.title': 'Isolated Worktree Review',
    'caps.4.desc': 'Bind each task to its own Git Worktree with side-by-side staged diffs and transaction-safe commit guards.',
    'caps.5.title': 'Editable System Flow',
    'caps.5.desc': 'Drive orthogonal architecture graphs via local scan or yi flow CLI; drag to edit nodes and hand changes straight back to AI.',
    'caps.6.title': 'DOM Annotate & Ghostty',
    'caps.6.desc': 'Snap & annotate live DOM elements directly into chat, paired with a low-latency native Ghostty VT terminal.',
    'caps.7.kbd': '@ · Memory',
    'caps.7.title': '13 @ Contexts & 3-Tier Memory',
    'caps.7.desc': 'Attach files, diffs, sessions, messages, and models via @, backed by Global, Project, and Bot long-term memory.',
    'engine.eyebrow': 'Headless Engine · E2EE Multi-Host Sync',
    'engine.title': 'Close the Window.<br>Continue on Any Device.',
    'engine.desc': 'Zero-GUI yi-engine hosts every session, polling queue, and Cron schedule independently. Pair desktops and mobile web over Noise_IK E2EE.',
    'engine.li0.t': 'Headless Daemon & Shared Multiplexer',
    'engine.li0.d': 'One warm runtime per provider persists model & effort settings while metering live streaming tok/s throughput.',
    'engine.li1.t': 'Persistent Session Polling & Zero-Miss Alerts',
    'engine.li1.d': 'Completions, approval requests, and @me alerts persist to disk while offline and surface immediately on reconnect.',
    'engine.li2.t': 'Multi-Host Fleet & Mobile Continuation',
    'engine.li2.d': 'Pair <a href="https://mobile.yicode.dev" target="_blank" rel="noopener noreferrer">mobile.yicode.dev</a> via 120s QR with full mobile support for group chats, flowcharts, mounts, and fleet dispatch.',
    'cli.tab.batch': 'Helper Sessions',
    'cli.tab.mount': 'Bots & Mounts',
    'cli.tab.sync': 'Multi-Host Sync',
    'cli.tab.headless': 'Headless Engine',
    'rel.eyebrow': 'Ed25519 Signed Releases',
    'rel.title': 'Download & Start Building.',
    'rel.ch.stable': 'Stable',
    'rel.ch.beta': 'Preview',
    'rel.verified': 'Ed25519 Signed · SHA-256 Verified',
    'rel.verifiedBeta': 'Preview Channel · Ed25519 Signed',
    'rel.verifiedStable': 'Stable Channel · Ed25519 Signed',
    'rel.notesHeading': 'Release Notes',
    'rel.loading': 'Fetching signed release manifest…',
    'rel.unavailable': 'Release manifest unavailable right now. Please refresh shortly.',
    'rel.zip': 'Download Portable ZIP Archive',
    'rel.macHint': 'On first launch, allow yi-code under System Settings → Privacy & Security.',
    'rel.winDlVer': 'Download for Windows v{v}',
    'rel.macDlVer': 'Download for macOS v{v}',
    'rel.previewSuffix': ' Preview',
    'rel.heroPillVer': 'v{v}{s} Live · Windows & macOS',
    'footer.tagline': 'Native Multi-Agent Engineering Workbench',
    'footer.mobile': 'Mobile Web',
    'footer.top': 'Top ↑',
    'common.copy': 'Copy',
    'common.copied': 'Copied',
    'common.copyFail': 'Failed',
    'common.close': 'Close',
  },
};

const SHOTS = {
  zh: [
    {
      srcDark: './workbench-review.webp',
      srcLight: './workbench-review-light.webp',
      title: '01 · 差异审查与提交',
      desc: '按 Git 工作树隔离多路任务，同屏逐行对照已暂存与未暂存差异。',
      alt: 'yi-code 差异审查与 Git 工作树界面',
    },
    {
      srcDark: './workbench-group.webp',
      srcLight: './workbench-group-light.webp',
      title: '02 · 全局 Bot 与多模型群聊',
      desc: '复用专属人设与跨项目记忆的全局 Bot，通过 @讨论 开展异构模型圆桌会诊。',
      alt: 'yi-code 全局 Bot 与多模型群聊圆桌会诊界面',
    },
    {
      srcDark: './workbench-collab.webp',
      srcLight: './workbench-collab-light.webp',
      title: '03 · 协助会话与归档回执',
      desc: '主会话派发独立协助会话，右侧集中追踪实时进度、插话审批与持久化回传通知。',
      alt: 'yi-code 协助会话协作面板界面',
    },
    {
      srcDark: './workbench-files.webp',
      srcLight: './workbench-files-light.webp',
      title: '04 · 源码与测试直览',
      desc: '无需切出对话流，右侧直接预览高亮源码与测试，或一键跳转外部编辑器。',
      alt: 'yi-code 源码语法高亮预览界面',
    },
  ],
  en: [
    {
      srcDark: './workbench-review.webp',
      srcLight: './workbench-review-light.webp',
      title: '01 · Worktree Diff & Commit',
      desc: 'Isolate parallel tasks in dedicated Git Worktrees and inspect staged vs. unstaged diffs.',
      alt: 'yi-code Git worktree diff review panel',
    },
    {
      srcDark: './workbench-group.webp',
      srcLight: './workbench-group-light.webp',
      title: '02 · Global Bots & Roundtable',
      desc: 'Assemble reusable persona Bots across Codex, OpenCode, and Antigravity for @discuss debates.',
      alt: 'yi-code Global Bots and multi-model roundtable chat',
    },
    {
      srcDark: './workbench-collab.webp',
      srcLight: './workbench-collab-light.webp',
      title: '03 · Interactive Helper Sessions',
      desc: 'Spin up parallel Helper Sessions and track live progress, steering, approvals, and receipts.',
      alt: 'yi-code Helper Sessions collaboration panel',
    },
    {
      srcDark: './workbench-files.webp',
      srcLight: './workbench-files-light.webp',
      title: '04 · Instant Source Inspection',
      desc: 'Preview syntax-highlighted source and tests inline, or jump straight to your external IDE.',
      alt: 'yi-code inline source preview panel',
    },
  ],
};

const SNIPPETS = {
  zh: {
    batch: `# 并行派发协助会话批次，支持按会话单独挂载扩展，完成后自动收批回传
yi session new $ws --agent codex     --text "实现 50ms 快照合并" --batch core
yi session new $ws --agent opencode  --skills yi-advisor --text "核查帧序" --batch core
yi session new $ws --agent codebuddy --mcp-servers browser --text "慢订阅压测" --batch core
yi session batch-close core --json`,
    mount: `# 定义全局专属人设 Bot，或为任意会话独立挂载 MCP、Skill 与工具组
yi bot save --name "架构审查" --agent codex --skills yi-advisor --text "聚焦背压边界"
yi bot run $ws $botId --notify --json

yi session extensions add $sid --skill release-guard --mcp browser --tool memory`,
    sync: `# 启用 Noise_IK 端到端加密主机共享，支持手机扫码与跨机派单
yi serve --share office
yi host invite --role operator

yi-code --connect --cloud office
yi fleet new office $ws --agent codex --text "运行全量回归测试"`,
    headless: `# 无窗口引擎常驻轮询全部会话与流程图，零遗漏推送 50ms 合并状态流
yi serve --json
yi session watch $sid --json
yi flow read --changes-only --json
yi schedule save --name "晨间巡检" --cron "0 9 * * 1-5" --agent codex --workspace $ws --text "核查提交"`,
  },
  en: {
    batch: `# Spin up parallel Helper Sessions with scoped mounts; auto-converge when done
yi session new $ws --agent codex     --text "Implement 50ms watch" --batch core
yi session new $ws --agent opencode  --skills yi-advisor --text "Audit order" --batch core
yi session new $ws --agent codebuddy --mcp-servers browser --text "Soak test" --batch core
yi session batch-close core --json`,
    mount: `# Save a Global Persona Bot, or mount MCP, Skill & Tool groups per session
yi bot save --name "Arch Audit" --agent codex --skills yi-advisor --text "Check state edges"
yi bot run $ws $botId --notify --json

yi session extensions add $sid --skill release-guard --mcp browser --tool memory`,
    sync: `# Share host over Noise_IK E2EE relay for mobile QR & cross-host fleet
yi serve --share office
yi host invite --role operator

yi-code --connect --cloud office
yi fleet new office $ws --agent codex --text "Run full regression suite"`,
    headless: `# Zero-GUI daemon with continuous session polling, flowcharts & Cron
yi serve --json
yi session watch $sid --json
yi flow read --changes-only --json
yi schedule save --name "Audit" --cron "0 9 * * 1-5" --agent codex --workspace $ws --text "Check commits"`,
  },
};

let currentLang = root.dataset.lang === 'en' ? 'en' : 'zh';
let currentTheme = root.dataset.theme === 'light' ? 'light' : 'dark';
let currentShot = 0;
let currentSnippet = 'batch';

function t(key) {
  return I18N[currentLang][key] ?? I18N.zh[key] ?? key;
}

function activeShotSrc(item) {
  return currentTheme === 'light' ? item.srcLight : item.srcDark;
}

/* =========================================================
   2. Live Dual-Channel Release Hydration (Stable + Preview)
   ========================================================= */
const releaseStore = {
  win: { stable: null, beta: null },
  mac: { stable: null, beta: null },
  activeChannel: 'beta',
  loaded: false,
  failed: false,
};

async function fetchSignedManifest(path, allowPrerelease) {
  const res = await fetch(path, { cache: 'no-store' });
  if (res.status === 404) return null;
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  const outer = await res.json();
  const rel = JSON.parse(outer.payload);
  const verRe = allowPrerelease ? /^\d+\.\d+\.\d+(?:-beta\.\d+)?$/ : /^\d+\.\d+\.\d+$/;
  if (!rel || !verRe.test(rel.version) || !/^[a-f0-9]{64}$/.test(rel.sha256) || !(rel.size > 0)) {
    throw new Error('Invalid manifest payload');
  }
  return rel;
}

function setBtnLabel(el, text) {
  const span = el.querySelector('.btn-label');
  if (span) span.textContent = text;
}

function parseNotesLines(raw) {
  const lines = String(raw || '').trim().split(/\r?\n/).map(s => s.trim()).filter(Boolean);
  const body = (lines.length > 1 && /^yi-code\s+v?\d+\.\d+\.\d+/i.test(lines[0]))
    ? lines.slice(1)
    : lines;
  return body.map(line => line.replace(/^[-*•]\s*/, '').trim()).filter(Boolean);
}

function renderUnifiedNotes(primaryRel, secondaryRel, locale) {
  const listEl = byId('rel-notes-list');
  const verEl = byId('rel-notes-ver');
  const dateEl = byId('rel-notes-date');
  if (!primaryRel) {
    verEl.hidden = true;
    dateEl.textContent = '';
    const li = document.createElement('li');
    li.textContent = t('rel.unavailable');
    listEl.replaceChildren(li);
    return;
  }

  const isPre = primaryRel.version.includes('-beta');
  verEl.textContent = `v${primaryRel.version}${isPre ? t('rel.previewSuffix') : ''}`;
  verEl.hidden = false;

  if (primaryRel.published_at) {
    dateEl.dateTime = primaryRel.published_at;
    dateEl.textContent = new Date(primaryRel.published_at).toLocaleDateString(locale);
  } else {
    dateEl.textContent = '';
  }

  const items = parseNotesLines(primaryRel.notes);
  if (secondaryRel && secondaryRel.version !== primaryRel.version && secondaryRel.notes !== primaryRel.notes) {
    for (const extra of parseNotesLines(secondaryRel.notes)) {
      items.push(`[v${secondaryRel.version}] ${extra}`);
    }
  }

  const nodes = items.map(item => {
    const li = document.createElement('li');
    const sepIdx = item.search(/[：:]/);
    if (sepIdx > 0 && sepIdx <= 24) {
      const strong = document.createElement('strong');
      strong.textContent = item.slice(0, sepIdx);
      li.append(strong, document.createTextNode(item.slice(sepIdx)));
    } else {
      li.textContent = item;
    }
    return li;
  });
  listEl.replaceChildren(...nodes);
}

function renderReleases() {
  if (!releaseStore.loaded) return;

  const ch = releaseStore.activeChannel;
  const winRel = releaseStore.win[ch] || releaseStore.win.stable || releaseStore.win.beta;
  const macRel = releaseStore.mac[ch] || releaseStore.mac.stable || releaseStore.mac.beta;
  const isBeta = ch === 'beta' || (!releaseStore.win.stable && !releaseStore.mac.stable);

  const hasBoth = Boolean(
    (releaseStore.win.stable || releaseStore.mac.stable) &&
    (releaseStore.win.beta || releaseStore.mac.beta) &&
    releaseStore.win.stable?.version !== releaseStore.win.beta?.version
  );
  const switchEl = byId('channel-switch');
  switchEl.hidden = !hasBoth;
  for (const btn of switchEl.querySelectorAll('[data-channel]')) {
    btn.setAttribute('aria-pressed', String(btn.dataset.channel === ch));
  }

  byId('channel-badge').textContent = isBeta ? t('rel.verifiedBeta') : t('rel.verifiedStable');

  const headlineVer = winRel?.version || macRel?.version;
  if (headlineVer) {
    const suffix = headlineVer.includes('-beta') ? t('rel.previewSuffix') : '';
    byId('hero-pill-version').textContent = t('rel.heroPillVer')
      .replace('{v}', headlineVer)
      .replace('{s}', suffix);
  }

  const locale = currentLang === 'en' ? 'en-US' : 'zh-CN';

  // Hydrate Windows card & Hero CTA
  if (winRel && winRel.installer?.file === `yi-code-Setup-${winRel.version}.exe`) {
    const inst = winRel.installer;
    const isPre = winRel.version.includes('-beta');
    byId('win-version').textContent = `v${winRel.version}${isPre ? t('rel.previewSuffix') : ''}`;
    byId('win-req').hidden = false;
    byId('win-size').textContent = `EXE · ${(inst.size / 1048576).toFixed(1)} MiB`;
    byId('win-hash').textContent = inst.sha256;
    byId('win-checksum').hidden = false;
    const label = t('rel.winDlVer').replace('{v}', winRel.version);
    for (const link of document.querySelectorAll('[data-win-dl]')) {
      link.href = `./${inst.file}`;
      setBtnLabel(link, label);
    }
    if (winRel.file === `yi-code-${winRel.version}-windows-x64.zip`) {
      const zip = byId('win-zip');
      zip.href = `./${winRel.file}`;
      zip.hidden = false;
    }
  }

  // Hydrate macOS card & Hero CTA
  if (macRel && macRel.file === `yi-code-${macRel.version}-macos-intel.dmg`) {
    const isPre = macRel.version.includes('-beta');
    byId('mac-version').textContent = `v${macRel.version}${isPre ? t('rel.previewSuffix') : ''}`;
    byId('mac-req').hidden = false;
    byId('mac-size').textContent = `DMG · ${(macRel.size / 1048576).toFixed(1)} MiB`;
    byId('mac-hash').textContent = macRel.sha256;
    byId('mac-checksum').hidden = false;
    const label = t('rel.macDlVer').replace('{v}', macRel.version);
    for (const link of document.querySelectorAll('[data-mac-dl]')) {
      link.href = `./${macRel.file}`;
      setBtnLabel(link, label);
    }
  }

  renderUnifiedNotes(winRel || macRel, winRel ? macRel : null, locale);
}

async function initReleases() {
  try {
    const [winStable, winBeta, macStable, macBeta] = await Promise.all([
      fetchSignedManifest('./update.json', false).catch(() => null),
      fetchSignedManifest('./beta-update.json', true).catch(() => null),
      fetchSignedManifest('./mac.json', false).catch(() => null),
      fetchSignedManifest('./beta-mac.json', true).catch(() => null),
    ]);
    releaseStore.win.stable = winStable;
    releaseStore.win.beta = winBeta;
    releaseStore.mac.stable = macStable;
    releaseStore.mac.beta = macBeta;
    releaseStore.activeChannel = (winStable || macStable) ? 'stable' : 'beta';
    releaseStore.loaded = true;
    renderReleases();
  } catch {
    releaseStore.loaded = true;
    releaseStore.failed = true;
    renderUnifiedNotes(null, null, currentLang === 'en' ? 'en-US' : 'zh-CN');
  }
}

for (const btn of document.querySelectorAll('[data-channel]')) {
  btn.addEventListener('click', () => {
    releaseStore.activeChannel = btn.dataset.channel;
    renderReleases();
  });
}

/* =========================================================
   3. Workbench Scene Switcher (Theme-Synced), Lightbox & CLI Console
   ========================================================= */
const shotTabs = [...document.querySelectorAll('[data-shot]')];
const shotImg = byId('shot-img');
const shotCaption = byId('shot-caption');
const lightbox = byId('lightbox');
const lightboxImg = byId('lightbox-img');
const lightboxTitle = byId('lightbox-title');

function renderShot() {
  const list = SHOTS[currentLang];
  const item = list[currentShot];
  const targetSrc = activeShotSrc(item);
  shotTabs.forEach((b, idx) => b.setAttribute('aria-selected', String(idx === currentShot)));
  if (shotImg.getAttribute('src') !== targetSrc) {
    shotImg.src = targetSrc;
  }
  shotImg.alt = item.alt;
  const strong = document.createElement('strong');
  strong.textContent = item.title;
  const span = document.createElement('span');
  span.textContent = item.desc;
  shotCaption.replaceChildren(strong, span);
  if (lightboxImg.getAttribute('src') !== targetSrc) {
    lightboxImg.src = targetSrc;
  }
  lightboxTitle.textContent = item.title;
  lightboxImg.alt = item.alt;
}

shotTabs.forEach((btn, idx) => {
  btn.addEventListener('click', () => {
    currentShot = idx;
    renderShot();
  });
  btn.addEventListener('keydown', e => {
    if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
      const dir = e.key === 'ArrowRight' ? 1 : -1;
      currentShot = (idx + dir + shotTabs.length) % shotTabs.length;
      renderShot();
      shotTabs[currentShot].focus();
    }
  });
});

function openLightbox() {
  const item = SHOTS[currentLang][currentShot];
  lightboxImg.src = activeShotSrc(item);
  lightboxTitle.textContent = item.title;
  if (typeof lightbox.showModal === 'function') lightbox.showModal();
}
byId('shot-trigger').addEventListener('click', openLightbox);
byId('zoom-btn').addEventListener('click', openLightbox);
byId('lightbox-close').addEventListener('click', () => lightbox.close());
lightbox.addEventListener('click', e => {
  if (e.target === lightbox) lightbox.close();
});

const snippetTabs = [...document.querySelectorAll('[data-snippet]')];
const snippetCode = byId('snippet-code');
const copyLabel = byId('copy-label');

function renderSnippet() {
  snippetTabs.forEach(b => b.setAttribute('aria-selected', String(b.dataset.snippet === currentSnippet)));
  snippetCode.textContent = SNIPPETS[currentLang][currentSnippet];
  copyLabel.textContent = t('common.copy');
}

snippetTabs.forEach(btn => {
  btn.addEventListener('click', () => {
    currentSnippet = btn.dataset.snippet;
    renderSnippet();
  });
});

async function copyWithFeedback(text, targetEl) {
  try {
    await navigator.clipboard.writeText(text);
    targetEl.textContent = t('common.copied');
  } catch {
    targetEl.textContent = t('common.copyFail');
  }
  setTimeout(() => {
    targetEl.textContent = t('common.copy');
  }, 1500);
}

byId('copy-snippet').addEventListener('click', () => copyWithFeedback(snippetCode.textContent, copyLabel));
for (const btn of document.querySelectorAll('[data-copy-target]')) {
  btn.addEventListener('click', () => {
    const code = byId(btn.dataset.copyTarget);
    if (code) copyWithFeedback(code.textContent, btn);
  });
}

/* =========================================================
   4. Language & Theme Toggles
   ========================================================= */
function applyLanguage(lang, persist = false) {
  currentLang = lang === 'en' ? 'en' : 'zh';
  root.dataset.lang = currentLang;
  root.lang = currentLang === 'en' ? 'en' : 'zh-CN';
  document.title = t('pageTitle');
  byId('lang-label').textContent = currentLang === 'en' ? '中文' : 'EN';

  for (const node of document.querySelectorAll('[data-i18n]')) {
    const key = node.dataset.i18n;
    if (releaseStore.loaded && (key === 'hero.pill' || key === 'rel.loading' || key === 'hero.winBtn' || key === 'hero.macBtn')) {
      continue;
    }
    node.textContent = t(key);
  }
  for (const node of document.querySelectorAll('[data-i18n-html]')) {
    node.innerHTML = t(node.dataset.i18nHtml);
  }

  renderShot();
  renderSnippet();
  if (releaseStore.loaded) renderReleases();

  if (persist) {
    try { localStorage.setItem('yi-lang', currentLang); } catch {}
  }
}

let shaderTargetLight = currentTheme === 'light' ? 1.0 : 0.0;

function applyTheme(theme, persist = false) {
  currentTheme = theme === 'light' ? 'light' : 'dark';
  root.dataset.theme = currentTheme;
  root.style.colorScheme = currentTheme;
  shaderTargetLight = currentTheme === 'light' ? 1.0 : 0.0;
  renderShot();
  if (persist) {
    try { localStorage.setItem('yi-theme', currentTheme); } catch {}
  }
  requestShaderFrame();
}

byId('lang-toggle').addEventListener('click', () => {
  applyLanguage(currentLang === 'zh' ? 'en' : 'zh', true);
});
byId('theme-toggle').addEventListener('click', () => {
  applyTheme(currentTheme === 'dark' ? 'light' : 'dark', true);
});

/* Warm-preload counterpart theme screenshot on idle so theme toggle is instant */
window.addEventListener('load', () => {
  setTimeout(() => {
    const item = SHOTS[currentLang][currentShot];
    const alt = currentTheme === 'light' ? item.srcDark : item.srcLight;
    const pre = new Image();
    pre.src = alt;
  }, 600);
}, { once: true });

/* Header scroll & Mobile menu */
const siteHeader = document.querySelector('.site-header');
const menuBtn = byId('menu');
const navEl = byId('nav');
function setMenu(open) {
  menuBtn.setAttribute('aria-expanded', String(open));
  navEl.classList.toggle('open', open);
}
document.addEventListener('click', e => {
  if (menuBtn.contains(e.target)) {
    setMenu(menuBtn.getAttribute('aria-expanded') === 'false');
  } else if (menuBtn.getAttribute('aria-expanded') === 'true') {
    setMenu(false);
  }
});
document.addEventListener('keydown', e => {
  if (e.key === 'Escape' && menuBtn.getAttribute('aria-expanded') === 'true') {
    setMenu(false);
  }
});

/* Scroll Reveal */
const revealObserver = new IntersectionObserver(entries => {
  for (const entry of entries) {
    if (entry.isIntersecting) {
      entry.target.classList.add('in-view');
      revealObserver.unobserve(entry.target);
    }
  }
}, { threshold: 0.1, rootMargin: '0px 0px -40px 0px' });
for (const el of document.querySelectorAll('.reveal')) {
  revealObserver.observe(el);
}

/* Pointer Spotlight & Micro-Tilt on Bento / Download Cards */
for (const card of document.querySelectorAll('[data-tilt]')) {
  card.addEventListener('pointermove', e => {
    if (reducedMotion.matches || e.pointerType === 'touch') return;
    const rect = card.getBoundingClientRect();
    const x = e.clientX - rect.left;
    const y = e.clientY - rect.top;
    const nx = (x / rect.width) - 0.5;
    const ny = (y / rect.height) - 0.5;
    card.style.setProperty('--mx', `${x.toFixed(0)}px`);
    card.style.setProperty('--my', `${y.toFixed(0)}px`);
    card.style.setProperty('--rx', `${(-ny * 3.2).toFixed(2)}deg`);
    card.style.setProperty('--ry', `${(nx * 3.2).toFixed(2)}deg`);
  });
  card.addEventListener('pointerleave', () => {
    card.style.setProperty('--rx', '0deg');
    card.style.setProperty('--ry', '0deg');
  });
}

/* =========================================================
   5. WebGL Conceptual Shader + 60fps Spring Parallax Engine
   ========================================================= */
const canvas = byId('webgl-stage');
let gl = null;
let uniforms = null;
let shaderLight = shaderTargetLight;

const VERT_SRC = `
attribute vec2 a_pos;
void main() {
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
`;

// Conceptual "Five-Stream Neural Prism Loom" shader:
// Deep obsidian dark mode calibrated so typography stays high-contrast (WCAG AA+),
// morphing smoothly into Porcelain Silk in light mode.
const FRAG_SRC = `
precision highp float;
uniform vec2 u_res;
uniform float u_time;
uniform vec2 u_ptr;
uniform float u_scroll;
uniform float u_light;

float hash(vec2 p) {
  return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453123);
}

mat2 rot(float a) {
  float c = cos(a), s = sin(a);
  return mat2(c, -s, s, c);
}

void main() {
  vec2 uv = (gl_FragCoord.xy - 0.5 * u_res) / min(u_res.x, u_res.y);
  vec2 ptr = (u_ptr - 0.5) * vec2(u_res.x / min(u_res.x, u_res.y), 1.0);

  vec2 p = uv;
  p.y += (u_scroll - 0.25) * 0.32;
  p *= rot(-0.14 + u_scroll * 0.22);

  vec2 dp = p - ptr * 0.55;
  float dist = length(dp);
  p -= dp * (0.11 / (0.35 + dist * dist * 2.6));

  float t = u_time * 0.26;
  vec2 warp = p;
  warp.x += 0.28 * sin(p.y * 2.3 + t * 1.1) + 0.14 * cos(p.x * 3.1 - t * 0.8);
  warp.y += 0.26 * cos(p.x * 2.1 - t * 0.9) + 0.14 * sin(p.y * 3.4 + t * 1.2);

  vec3 accumDark = vec3(0.0);
  vec3 accumLight = vec3(0.0);

  for (int i = 0; i < 5; i++) {
    float fi = float(i);
    float phase = fi * 0.62 + u_scroll * 1.35;
    float freq = 1.45 + fi * 0.24;
    float wave = sin(warp.x * freq + t * (0.85 + fi * 0.11) + phase) * (0.30 + fi * 0.045);
    float d = abs(warp.y - wave + (fi - 2.0) * 0.075);

    float core = 0.010 / (0.013 + d * d * 7.2);
    float halo = exp(-d * 4.8) * 0.34;
    float energy = core * 0.60 + halo;

    vec3 cDark = mix(
      vec3(0.46, 0.40, 1.00),
      vec3(0.22, 0.78, 0.98),
      fi / 4.0
    );
    if (i == 2) cDark = vec3(0.68, 0.56, 1.00);
    if (i == 4) cDark = vec3(0.30, 0.86, 0.72);

    vec3 cLight = mix(
      vec3(0.34, 0.32, 0.92),
      vec3(0.08, 0.58, 0.90),
      fi / 4.0
    );
    if (i == 2) cLight = vec3(0.54, 0.38, 0.96);

    accumDark += cDark * energy;
    accumLight += cLight * (core * 0.26 + halo * 0.30);
  }

  float ptrGlow = exp(-dist * 2.6);
  accumDark += vec3(0.48, 0.44, 1.0) * ptrGlow * 0.12;
  accumLight += vec3(0.36, 0.38, 0.95) * ptrGlow * 0.08;

  // Deep high-contrast obsidian cosmos in Dark mode
  vec3 baseDark = vec3(0.014, 0.020, 0.043);
  vec3 colDark = baseDark + accumDark * 0.28;
  colDark = 1.0 - exp(-colDark * 1.12);

  // Gallery porcelain + iridescent prism silk in Light mode
  vec3 baseLight = vec3(0.965, 0.973, 0.990);
  vec3 silkTint = mix(vec3(0.89, 0.91, 0.99), vec3(0.84, 0.93, 0.99), clamp(uv.x + 0.5, 0.0, 1.0));
  float totalLum = clamp(dot(accumLight, vec3(0.333)), 0.0, 0.85);
  vec3 colLight = mix(baseLight, silkTint - accumLight * 0.18, totalLum * 0.72) + accumLight * 0.09;

  vec3 color = mix(colDark, clamp(colLight, 0.0, 1.0), u_light);
  color += (hash(gl_FragCoord.xy + fract(u_time)) - 0.5) / 255.0;

  gl_FragColor = vec4(color, 1.0);
}
`;

function compileShader(ctx, type, src) {
  const sh = ctx.createShader(type);
  ctx.shaderSource(sh, src);
  ctx.compileShader(sh);
  if (!ctx.getShaderParameter(sh, ctx.COMPILE_STATUS)) {
    ctx.deleteShader(sh);
    return null;
  }
  return sh;
}

function initWebGL() {
  if (!canvas) return;
  const ctx = canvas.getContext('webgl', {
    alpha: false,
    antialias: false,
    depth: false,
    stencil: false,
    powerPreference: 'low-power',
  });
  if (!ctx) return;

  const vs = compileShader(ctx, ctx.VERTEX_SHADER, VERT_SRC);
  const fs = compileShader(ctx, ctx.FRAGMENT_SHADER, FRAG_SRC);
  if (!vs || !fs) return;

  const prog = ctx.createProgram();
  ctx.attachShader(prog, vs);
  ctx.attachShader(prog, fs);
  ctx.linkProgram(prog);
  if (!ctx.getProgramParameter(prog, ctx.LINK_STATUS)) return;

  ctx.useProgram(prog);
  const buf = ctx.createBuffer();
  ctx.bindBuffer(ctx.ARRAY_BUFFER, buf);
  ctx.bufferData(ctx.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), ctx.STATIC_DRAW);

  const loc = ctx.getAttribLocation(prog, 'a_pos');
  ctx.enableVertexAttribArray(loc);
  ctx.vertexAttribPointer(loc, 2, ctx.FLOAT, false, 0, 0);

  gl = ctx;
  uniforms = {
    res: ctx.getUniformLocation(prog, 'u_res'),
    time: ctx.getUniformLocation(prog, 'u_time'),
    ptr: ctx.getUniformLocation(prog, 'u_ptr'),
    scroll: ctx.getUniformLocation(prog, 'u_scroll'),
    light: ctx.getUniformLocation(prog, 'u_light'),
  };
  resizeWebGL();
}

function resizeWebGL() {
  if (!gl) return;
  const dpr = Math.min(window.devicePixelRatio || 1, 1.75);
  const w = Math.max(1, Math.floor(window.innerWidth * dpr));
  const h = Math.max(1, Math.floor(window.innerHeight * dpr));
  if (canvas.width !== w || canvas.height !== h) {
    canvas.width = w;
    canvas.height = h;
    gl.viewport(0, 0, w, h);
  }
}

/* Pre-computed parallax layout metrics (zero getBoundingClientRect in rAF!) */
const parallaxItems = [];
const stageRig = byId('stage-rig');
const stageCard = byId('stage-card');
let stageMetrics = { top: 600, height: 700 };
let maxScroll = 2000;
let viewH = window.innerHeight || 900;
let viewW = window.innerWidth || 1440;

function measureLayout() {
  viewH = window.innerHeight || 900;
  viewW = window.innerWidth || 1440;
  const sy = window.scrollY || 0;

  parallaxItems.length = 0;
  for (const el of document.querySelectorAll('[data-parallax]')) {
    const prev = el.style.transform;
    el.style.transform = 'none';
    const rect = el.getBoundingClientRect();
    el.style.transform = prev;
    parallaxItems.push({
      el,
      speed: Number.parseFloat(el.dataset.parallax) || 0,
      centerY: rect.top + sy + rect.height * 0.5,
    });
  }

  if (stageRig) {
    const r = stageRig.getBoundingClientRect();
    stageMetrics = { top: r.top + sy, height: Math.max(1, r.height) };
  }
  maxScroll = Math.max(1, document.documentElement.scrollHeight - viewH);
}

let targetScroll = window.scrollY || 0;
let smoothScroll = targetScroll;
let targetPtrX = 0.5;
let targetPtrY = 0.35;
let smoothPtrX = 0.5;
let smoothPtrY = 0.35;
let rafId = 0;
const t0 = performance.now();

function syncHeader() {
  if (siteHeader) siteHeader.classList.toggle('scrolled', (window.scrollY || 0) > 12);
}

window.addEventListener('scroll', () => {
  targetScroll = window.scrollY || 0;
  syncHeader();
  if (reducedMotion.matches) requestShaderFrame();
}, { passive: true });

window.addEventListener('pointermove', e => {
  if (e.pointerType === 'touch') return;
  targetPtrX = e.clientX / Math.max(1, viewW);
  targetPtrY = 1.0 - (e.clientY / Math.max(1, viewH));
}, { passive: true });

window.addEventListener('resize', () => {
  resizeWebGL();
  measureLayout();
  requestShaderFrame();
}, { passive: true });

function updateParallaxDOM() {
  if (reducedMotion.matches || viewW < 640) {
    for (const item of parallaxItems) item.el.style.transform = '';
    if (stageCard) {
      stageCard.style.setProperty('--rig-rx', '0deg');
      stageCard.style.setProperty('--rig-ry', '0deg');
      stageCard.style.setProperty('--rig-scale', '1');
      stageCard.style.setProperty('--rig-y', '0px');
    }
    return;
  }

  const vpCenter = smoothScroll + viewH * 0.5;
  for (const item of parallaxItems) {
    const delta = vpCenter - item.centerY;
    const offset = Math.max(-110, Math.min(110, delta * item.speed));
    item.el.style.transform = `translate3d(0, ${offset.toFixed(2)}px, 0)`;
  }

  if (stageCard) {
    const stageCenter = stageMetrics.top + stageMetrics.height * 0.42;
    const distToFocus = (stageCenter - vpCenter) / Math.max(420, viewH * 0.78);
    const entry = Math.max(0, Math.min(1, distToFocus));
    const ptrRx = (smoothPtrY - 0.5) * 2.2;
    const ptrRy = (smoothPtrX - 0.5) * 2.8;
    const rx = entry * 10.5 + ptrRx * (1 - entry * 0.5);
    const ry = ptrRy * (1 - entry * 0.4);
    const scale = 1 - entry * 0.055;
    const yShift = entry * 28;

    stageCard.style.setProperty('--rig-rx', `${rx.toFixed(2)}deg`);
    stageCard.style.setProperty('--rig-ry', `${ry.toFixed(2)}deg`);
    stageCard.style.setProperty('--rig-scale', scale.toFixed(4));
    stageCard.style.setProperty('--rig-y', `${yShift.toFixed(1)}px`);
    stageCard.style.setProperty('--gx', `${(smoothPtrX * 100).toFixed(1)}%`);
    stageCard.style.setProperty('--gy', `${((1 - smoothPtrY) * 100).toFixed(1)}%`);
  }
}

function drawWebGL(now) {
  if (!gl || !uniforms) return;
  const elapsed = reducedMotion.matches ? 2.4 : (now - t0) * 0.001;
  const normScroll = Math.max(0, Math.min(1, smoothScroll / maxScroll));
  gl.uniform2f(uniforms.res, canvas.width, canvas.height);
  gl.uniform1f(uniforms.time, elapsed);
  gl.uniform2f(uniforms.ptr, smoothPtrX, smoothPtrY);
  gl.uniform1f(uniforms.scroll, normScroll);
  gl.uniform1f(uniforms.light, shaderLight);
  gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
}

function tick(now) {
  rafId = 0;
  if (document.hidden) return;

  smoothScroll += (targetScroll - smoothScroll) * 0.12;
  smoothPtrX += (targetPtrX - smoothPtrX) * 0.075;
  smoothPtrY += (targetPtrY - smoothPtrY) * 0.075;
  shaderLight += (shaderTargetLight - shaderLight) * 0.10;

  updateParallaxDOM();
  drawWebGL(now);

  if (!reducedMotion.matches || Math.abs(shaderTargetLight - shaderLight) > 0.003) {
    rafId = requestAnimationFrame(tick);
  }
}

function requestShaderFrame() {
  if (!rafId && !document.hidden) {
    rafId = requestAnimationFrame(tick);
  }
}

document.addEventListener('visibilitychange', () => {
  if (!document.hidden) requestShaderFrame();
});

if (canvas) {
  canvas.addEventListener('webglcontextlost', e => {
    e.preventDefault();
    gl = null;
  });
  canvas.addEventListener('webglcontextrestored', () => {
    initWebGL();
    requestShaderFrame();
  });
}

/* =========================================================
   6. Boot Initialization
   ========================================================= */
applyLanguage(currentLang, false);
syncHeader();
initWebGL();
measureLayout();
requestShaderFrame();
initReleases();
window.addEventListener('load', measureLayout, { once: true });
