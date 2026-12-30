const byId = id => document.getElementById(id);

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, val] of Object.entries(attrs)) {
    if (val === undefined || val === null || val === false) continue;
    if (key === 'className') node.className = val;
    else if (key === 'hidden') node.hidden = Boolean(val);
    else node.setAttribute(key, String(val));
  }
  for (const child of children.flat()) {
    if (child === undefined || child === null || child === false) continue;
    node.append(typeof child === 'string' ? document.createTextNode(child) : child);
  }
  return node;
}

function setButtonLabel(link, text) {
  const label = link.querySelector('.btn-label');
  if (label) label.textContent = text;
}

/* =========================================================
   官方签名发布清单读取与下载按钮水合（支持正式版与测试渠道回退）
   ========================================================= */
async function fetchManifest(primaryPath, fallbackPath) {
  for (const [path, isBeta] of [[primaryPath, false], [fallbackPath, true]]) {
    if (!path) continue;
    const response = await fetch(path, { cache: 'no-store' });
    if (response.status === 404) continue;
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    const release = JSON.parse((await response.json()).payload);
    if (!release || typeof release !== 'object') throw new Error('无效的发布清单');
    return { release, isBeta };
  }
  return null;
}

async function loadRelease() {
  const found = await fetchManifest('./update.json', './beta-update.json');
  if (!found) {
    byId('notes').textContent = '当前环境未挂载在线更新清单；正式发布部署后将在此自动展示版本号、更新说明与安装包 SHA-256。';
    for (const link of document.querySelectorAll('[data-download]')) {
      setButtonLabel(link, '等待同步 Windows 发行包');
    }
    return;
  }
  const { release, isBeta } = found;
  const installer = release.installer;
  const verPattern = isBeta ? /^\d+\.\d+\.\d+(?:-beta\.\d+)?$/ : /^\d+\.\d+\.\d+$/;
  if (
    !verPattern.test(release.version) ||
    !/^[a-f0-9]{64}$/.test(release.sha256) ||
    installer?.file !== `yi-code-Setup-${release.version}.exe` ||
    !/^[a-f0-9]{64}$/.test(installer.sha256) ||
    !(installer.size > 0)
  ) {
    throw new Error('无效的 Windows 发布清单');
  }

  const channelSuffix = isBeta ? ' 预览版' : '';
  byId('version').textContent = `yi-code v${release.version}${channelSuffix}`;
  byId('announcement').textContent = `Windows v${release.version}`;
  byId('notes').textContent = release.notes;
  byId('size').textContent = `x64 · EXE · ${(installer.size / 1024 / 1024).toFixed(1)} MiB`;
  byId('hash').textContent = installer.sha256;
  byId('checksum').hidden = false;
  const date = byId('win-date');
  if (date && release.published_at) {
    date.dateTime = release.published_at;
    date.textContent = new Date(release.published_at).toLocaleDateString('zh-CN');
  }
  for (const link of document.querySelectorAll('[data-download], [data-hero-download]')) {
    link.href = `./${installer.file}`;
    link.download = installer.file;
    setButtonLabel(link, `下载 Windows 版 v${release.version}`);
  }
}
loadRelease().catch(() => {
  byId('notes').textContent = '暂时无法连接发布清单服务，请稍后刷新页面重试。';
  for (const link of document.querySelectorAll('[data-download]')) {
    setButtonLabel(link, 'Windows 下载暂不可用');
  }
});

async function loadMacRelease() {
  const found = await fetchManifest('./mac.json', './beta-mac.json');
  if (!found) {
    byId('mac-notes').textContent = '当前环境未挂载 macOS 清单；正式部署后可在此直接下载 DMG 镜像。';
    for (const link of document.querySelectorAll('[data-mac]')) {
      setButtonLabel(link, '等待同步 Mac 发行包');
    }
    return;
  }
  const { release, isBeta } = found;
  const verPattern = isBeta ? /^\d+\.\d+\.\d+(?:-beta\.\d+)?$/ : /^\d+\.\d+\.\d+$/;
  if (
    !verPattern.test(release.version) ||
    release.file !== `yi-code-${release.version}-macos-intel.dmg` ||
    !/^[a-f0-9]{64}$/.test(release.sha256) ||
    !(release.size > 0)
  ) {
    throw new Error('无效的 Mac 发布清单');
  }
  byId('mac-notes').textContent = release.notes;
  byId('mac-version').textContent = `v${release.version} 预览版`;
  byId('mac-announcement').textContent = `macOS v${release.version}`;
  byId('mac-size').textContent = `Intel · DMG · ${(release.size / 1024 / 1024).toFixed(1)} MiB`;
  byId('mac-hash').textContent = release.sha256;
  byId('mac-checksum').hidden = false;
  const macDate = byId('mac-date');
  if (macDate && release.published_at) {
    macDate.dateTime = release.published_at;
    macDate.textContent = new Date(release.published_at).toLocaleDateString('zh-CN');
  }
  for (const link of document.querySelectorAll('[data-mac]')) {
    link.href = `./${release.file}`;
    link.download = release.file;
    setButtonLabel(link, `下载 Mac 版 v${release.version}`);
  }
}
loadMacRelease().catch(() => {
  byId('mac-notes').textContent = '暂时无法获取 Mac 发布清单，请稍后刷新页面重试。';
  for (const link of document.querySelectorAll('[data-mac]')) {
    setButtonLabel(link, 'Mac 下载暂不可用');
  }
});

/* =========================================================
   顶栏滚动与移动端菜单
   ========================================================= */
const siteHeader = document.querySelector('.site-header');
function syncHeaderScroll() {
  if (siteHeader) siteHeader.classList.toggle('scrolled', window.scrollY > 10);
}
window.addEventListener('scroll', syncHeaderScroll, { passive: true });
syncHeaderScroll();

const menu = byId('menu');
const nav = byId('nav');
function setMenu(open) {
  menu.setAttribute('aria-expanded', String(open));
  nav.classList.toggle('open', open);
}
document.addEventListener('click', event => {
  if (menu.contains(event.target)) {
    setMenu(menu.getAttribute('aria-expanded') === 'false');
  } else if (menu.getAttribute('aria-expanded') === 'true' && !nav.contains(event.target)) {
    setMenu(false);
  }
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && menu.getAttribute('aria-expanded') === 'true') {
    setMenu(false);
    menu.focus();
  }
});

/* =========================================================
   暗色实机截图切换与原图灯箱（纯手动切换，无自动巡览）
   ========================================================= */
const shots = [
  {
    src: './workbench-review.webp',
    title: '01 · 差异审查与提交',
    desc: '左侧按项目与 Git 工作树组织多路任务，中间保留完整操作记录，右侧逐行对照已暂存与未暂存差异并直接提交。',
    alt: 'yi-code 暗色工作台实机截图：左侧多项目与 Git 工作树，中间智能体工程对话，右侧 Git 差异审查与提交面板',
  },
  {
    src: './workbench-group.webp',
    title: '02 · 多模型群聊会诊',
    desc: 'Codex、OpenCode 与 Antigravity 共享同一工作树上下文，通过 @讨论 顺序交锋并在 @我 节点收敛给人类拍板。',
    alt: 'yi-code 暗色工作台实机截图：多模型群聊会诊界面，左侧为 Bot 与群聊列表，中间展示 @讨论 顺位评审结论，右侧保留当前工作树差异',
  },
  {
    src: './workbench-collab.webp',
    title: '03 · 异步协作回传',
    desc: '主会话并行派出多个后台协助任务，右侧协作面板集中追踪当前会话与已归档回执，随时切入接管或复核。',
    alt: 'yi-code 暗色工作台实机截图：右侧协作面板展示当前会话派发的多个后台协助会话与已归档记录',
  },
  {
    src: './workbench-files.webp',
    title: '04 · 源码与测试预览',
    desc: '在不离开对话流的前提下，右侧文件树直接预览工作树中的源码与回归测试，也可一键跳转至外部编辑器。',
    alt: 'yi-code 暗色工作台实机截图：右侧打开 tests/backpressure.rs 暗色语法高亮源码预览',
  },
];

let currentShot = 0;
const shotTabs = [...document.querySelectorAll('[data-shot]')];
const shotImg = byId('shot-img');
const shotCaption = byId('shot-caption');
const lightbox = byId('lightbox');
const lightboxImg = byId('lightbox-img');
const lightboxTitle = byId('lightbox-title');

function selectShot(index) {
  currentShot = index;
  const item = shots[index];
  shotTabs.forEach((btn, i) => btn.setAttribute('aria-selected', String(i === index)));
  shotImg.src = item.src;
  shotImg.alt = item.alt;
  shotCaption.replaceChildren(el('strong', {}, item.title), el('span', {}, item.desc));
}

shotTabs.forEach((btn, idx) => {
  btn.addEventListener('click', () => selectShot(idx));
  btn.addEventListener('keydown', event => {
    if (event.key === 'ArrowRight') {
      const next = (idx + 1) % shots.length;
      selectShot(next);
      shotTabs[next].focus();
    } else if (event.key === 'ArrowLeft') {
      const prev = (idx - 1 + shots.length) % shots.length;
      selectShot(prev);
      shotTabs[prev].focus();
    }
  });
});

function openLightbox() {
  const item = shots[currentShot];
  lightboxImg.src = item.src;
  lightboxImg.alt = item.alt;
  lightboxTitle.textContent = item.title;
  if (typeof lightbox.showModal === 'function') {
    lightbox.showModal();
  }
}

byId('shot-trigger').addEventListener('click', openLightbox);
byId('zoom-btn').addEventListener('click', openLightbox);
byId('lightbox-close').addEventListener('click', () => lightbox.close());
lightbox.addEventListener('click', event => {
  if (event.target === lightbox) lightbox.close();
});

/* =========================================================
   命令行与自动化协议切换 + 一键复制
   ========================================================= */
const snippets = {
  batch: `# 在托管会话或自动化脚本中并行派发多智能体批次
$ws = $env:YI_CODE_WORKSPACE_ID
yi session new $ws --agent codex --text '改造 50ms 快照合并' --batch ipc --json
yi session new $ws --agent opencode --text '核查重连帧头边界' --batch ipc --json
yi session new $ws --agent codebuddy --text '运行并发浸泡压测' --batch ipc --json
yi session batch-close ipc --json`,

  headless: `# 启动零 GUI 依赖的独立后台宿主并订阅实时快照流
yi serve --json

# 在任意终端或外部工具中按 50ms 合并推送 NDJSON 状态更新
yi session watch chat-ipc-backpressure --json

# 打开桌面多窗口共同监控同一份后台引擎状态
yi-code --connect`,

  schedule: `# 创建工作日早 9 点无人值守回归巡检（休眠唤醒不重复补跑）
yi schedule create $ws \\
  --name '工作日晨间回归' \\
  --cron '0 9 * * 1-5' \\
  --agent codex \\
  --prompt '拉取最新变更并运行关键集成测试，异常时汇总失败原因' \\
  --json`,

  mcp: `# 安装自定义技能包并装配可被智能体调用的 MCP 服务
yi skill install ./team-skills/release-check --json
yi mcp create repo-ops --transport stdio --command 'node' --arg './tools/mcp.mjs' --json
yi mcp test repo-ops --json`,
};

const snippetTabs = [...document.querySelectorAll('[data-snippet]')];
const snippetCode = byId('snippet-code');
const copyBtn = byId('copy-snippet');
const copyLabel = byId('copy-label');

snippetTabs.forEach(btn => {
  btn.addEventListener('click', () => {
    const key = btn.dataset.snippet;
    snippetTabs.forEach(b => b.setAttribute('aria-pressed', String(b === btn)));
    snippetCode.textContent = snippets[key];
    copyLabel.textContent = '复制';
  });
});

async function copyText(text, labelEl, doneText = '已复制') {
  try {
    await navigator.clipboard.writeText(text);
    const prev = labelEl.textContent;
    labelEl.textContent = doneText;
    setTimeout(() => {
      labelEl.textContent = prev;
    }, 1600);
  } catch {
    labelEl.textContent = '复制失败';
  }
}

copyBtn.addEventListener('click', () => copyText(snippetCode.textContent, copyLabel));
for (const btn of document.querySelectorAll('[data-copy-target]')) {
  btn.addEventListener('click', () => {
    const target = byId(btn.dataset.copyTarget);
    if (target) copyText(target.textContent, btn);
  });
}
