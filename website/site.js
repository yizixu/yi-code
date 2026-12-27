const byId = id => document.getElementById(id);

function setButtonLabel(link, text) {
  const label = link.querySelector('.btn-label');
  label.textContent = text;
}

async function readRelease(path, platform, notes, links) {
  const response = await fetch(path, { cache: 'no-store' });
  if (response.status === 404) {
    byId(notes).textContent = '首个版本发布后，可在这里下载安装包并查看更新说明。';
    for (const link of document.querySelectorAll(links)) {
      setButtonLabel(link, `${platform} 版尚未发布`);
    }
    return null;
  }
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const release = JSON.parse((await response.json()).payload);
  if (!release || typeof release !== 'object') throw new Error('无效的发布清单');
  return release;
}

async function loadRelease() {
  const release = await readRelease('./update.json', 'Windows', 'notes', '[data-download]');
  if (!release) return;
  const installer = release.installer;
  if (
    !/^\d+\.\d+\.\d+$/.test(release.version) ||
    !/^[a-f0-9]{64}$/.test(release.sha256) ||
    installer?.file !== `yi-code-Setup-${release.version}.exe` ||
    !/^[a-f0-9]{64}$/.test(installer.sha256) ||
    !(installer.size > 0)
  ) {
    throw new Error('无效的发布清单');
  }

  byId('version').textContent = `yi-code v${release.version}`;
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
  for (const link of document.querySelectorAll('[data-download]')) {
    link.href = `./${installer.file}`;
    link.download = installer.file;
  }
}
loadRelease().catch(() => {
  byId('notes').textContent = '暂时无法获取发布包，请刷新页面重试。';
  for (const link of document.querySelectorAll('[data-download]')) {
    setButtonLabel(link, '下载暂不可用');
  }
});

async function loadMacRelease() {
  const release = await readRelease('./mac.json', 'Mac', 'mac-notes', '[data-mac]');
  if (!release) return;
  if (
    !/^\d+\.\d+\.\d+$/.test(release.version) ||
    release.file !== `yi-code-${release.version}-macos-intel.dmg` ||
    !/^[a-f0-9]{64}$/.test(release.sha256) ||
    !(release.size > 0)
  ) {
    throw new Error('无效的 Mac 发布清单');
  }
  byId('mac-notes').textContent = release.notes;
  byId('mac-version').textContent = `v${release.version} 预览版`;
  byId('mac-announcement').textContent = `Mac v${release.version} 预览版`;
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
  }
}
loadMacRelease().catch(() => {
  byId('mac-notes').textContent = '暂时无法获取 Mac 发布包，请刷新页面重试。';
  for (const link of document.querySelectorAll('[data-mac]')) {
    setButtonLabel(link, 'Mac 下载暂不可用');
  }
});

/* 顶栏滚动质感与移动端菜单 */
const siteHeader = document.querySelector('.site-header');
function syncHeaderScroll() {
  if (siteHeader) siteHeader.classList.toggle('scrolled', window.scrollY > 12);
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
  } else if (menu.getAttribute('aria-expanded') === 'true') {
    setMenu(false);
  }
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && menu.getAttribute('aria-expanded') === 'true') {
    setMenu(false);
    menu.focus();
  }
});

/* 工作台截图切换与放大 */
const shots = [...document.querySelectorAll('#zoom img')];
const scenes = [...document.querySelectorAll('.scenes button')];
const demoFrame = byId('demo-frame');
const sceneCaption = byId('scene-caption');
const playbackLabel = byId('playback-label');
const playbackIcon = byId('playback-icon');

const sceneDescriptions = [
  {
    title: '01 · 实时搜索',
    text: '给搜索框加上防抖，在右侧对照 Git 差异，检查旧的计时器是否已清除。',
  },
  {
    title: '02 · 单元测试',
    text: '切到测试会话，核对连续输入、清空和卸载三个用例。',
  },
  {
    title: '03 · 代码审查',
    text: '核对暂存的两个文件，让智能体起草提交说明，确认后提交。',
  },
  {
    title: '04 · 代码质量',
    text: '扫描示例项目，在右侧热力图中找到缺少测试的文件。',
  },
];

let current = 0;
let timer;

function renderCaption(index) {
  const item = sceneDescriptions[index];
  if (!item || !sceneCaption) return;
  const strong = document.createElement('strong');
  strong.textContent = item.title;
  const span = document.createElement('span');
  span.textContent = item.text;
  sceneCaption.replaceChildren(strong, span);
}

function selectScene(index) {
  current = (index + shots.length) % shots.length;
  shots.forEach((shot, i) => {
    shot.hidden = i !== current;
    scenes[i].setAttribute('aria-pressed', String(i === current));
  });
  renderCaption(current);
  if (demoFrame && timer) {
    demoFrame.dataset.playing = 'false';
    void demoFrame.offsetWidth;
    demoFrame.dataset.playing = 'true';
  }
}

function pause() {
  clearInterval(timer);
  timer = undefined;
  if (demoFrame) demoFrame.dataset.playing = 'false';
  if (playbackIcon) playbackIcon.setAttribute('href', '#play');
  if (playbackLabel) {
    playbackLabel.textContent = current === shots.length - 1 ? '重新播放' : '播放演示';
  }
}

function play() {
  pause();
  if (current === shots.length - 1) selectScene(0);
  if (demoFrame) demoFrame.dataset.playing = 'true';
  if (playbackIcon) playbackIcon.setAttribute('href', '#pause');
  if (playbackLabel) playbackLabel.textContent = '暂停演示';
  timer = setInterval(() => {
    selectScene(current + 1);
    if (current === shots.length - 1) pause();
  }, 5500);
}

for (const buttons of [scenes, document.querySelectorAll('.hotspots button, .hotspot-quality')]) {
  buttons.forEach((button, index) => {
    button.addEventListener('click', () => {
      selectScene(index);
      pause();
    });
  });
}
byId('watch').addEventListener('click', () => {
  selectScene(0);
  play();
});
byId('playback').addEventListener('click', () => (timer ? pause() : play()));
byId('next').addEventListener('click', () => {
  selectScene(current + 1);
  pause();
});

const viewer = byId('viewer');
const viewerTitle = byId('viewer-title');
function openShotModal(index) {
  pause();
  const shot = shots[index];
  if (!shot) return;
  const enlarged = viewer.querySelector('.enlarged');
  const clone = shot.cloneNode();
  clone.hidden = false;
  enlarged.replaceChildren(clone);
  if (viewerTitle && sceneDescriptions[index]) {
    viewerTitle.textContent = `工作台实机预览 · ${sceneDescriptions[index].title}`;
  }
  viewer.showModal();
  const focus = index === 3 ? 0.8 : 0.42;
  enlarged.scrollLeft = Math.max(0, enlarged.scrollWidth * focus - enlarged.clientWidth / 2);
  enlarged.scrollTop = 0;
}
byId('zoom').addEventListener('click', () => openShotModal(current));
byId('open-quality-shot').addEventListener('click', () => openShotModal(3));
viewer.addEventListener('click', event => {
  if (event.target === viewer) viewer.close();
});

/* 四幕工作流剧场：WAI-ARIA Tablist + 面板内子视图切换 */
const wfTabs = [...document.querySelectorAll('.wf-tab')];
const wfPanels = [...document.querySelectorAll('.wf-panel')];

function activateWorkflow(index, focusTab = false) {
  const target = (index + wfTabs.length) % wfTabs.length;
  wfTabs.forEach((tab, i) => {
    const active = i === target;
    tab.setAttribute('aria-selected', String(active));
    tab.tabIndex = active ? 0 : -1;
    wfPanels[i].hidden = !active;
  });
  if (focusTab) wfTabs[target].focus();
}

wfTabs.forEach((tab, index) => {
  tab.addEventListener('click', () => activateWorkflow(index));
  tab.addEventListener('keydown', event => {
    if (event.key === 'ArrowDown' || event.key === 'ArrowRight') {
      event.preventDefault();
      activateWorkflow(index + 1, true);
    } else if (event.key === 'ArrowUp' || event.key === 'ArrowLeft') {
      event.preventDefault();
      activateWorkflow(index - 1, true);
    } else if (event.key === 'Home') {
      event.preventDefault();
      activateWorkflow(0, true);
    } else if (event.key === 'End') {
      event.preventDefault();
      activateWorkflow(wfTabs.length - 1, true);
    }
  });
});

function bindPaneGroup(buttonAttr, paneAttr) {
  const buttons = [...document.querySelectorAll(`[${buttonAttr}]`)];
  const panes = [...document.querySelectorAll(`[${paneAttr}]`)];
  buttons.forEach(btn => {
    btn.addEventListener('click', () => {
      const value = btn.getAttribute(buttonAttr);
      buttons.forEach(b => b.setAttribute('aria-pressed', String(b === btn)));
      panes.forEach(p => {
        p.hidden = p.getAttribute(paneAttr) !== value;
      });
    });
  });
}
bindPaneGroup('data-subview', 'data-pane');
bindPaneGroup('data-groupmode', 'data-group');
bindPaneGroup('data-chatctrl', 'data-ctrl');
bindPaneGroup('data-gitview', 'data-git');

/* 四维代码质量 Treemap 与 AI 接手体检卡交互 */
const insightsFiles = {
  router: {
    path: 'src/session/turn_router.rs',
    sub: '全文 18.4k T · 7 切片 · 最大窗口 3.8k T · 证据可用度 95%',
    tones: { difficulty: 'high', window: 'high', coupling: 'high', patch: 'low', verify: 'mid' },
    labels: {
      difficulty: '难度 78',
      window: '窗口 3.8k T',
      coupling: '联动 78%',
      patch: '歧义 14',
      verify: '邻近测试',
    },
    badge: {
      difficulty: ['high', '难度 78 · 较难接手'],
      window: ['high', '窗口 3.8k T · 超大函数'],
      coupling: ['high', '联动 82 · 跨层高频共变'],
      patch: ['low', '歧义 14 · 锚点清晰'],
      verify: ['mid', '验证 55 · 缺直接单测'],
    },
    tags: [
      ['high', '超大编辑窗口 · 3.8k T'],
      ['high', '跨层历史联动 · 7/9 次'],
      ['mid', '缺直接验证入口'],
    ],
    fns: [
      ['reconcile_turn_queue()', 'L142', '3.8k T', 'v-warn', '邻近测试'],
      ['dispatch_steer_request()', 'L418', '1.9k T', 'v-ok', '直接验证'],
    ],
    coupling: '[跨层联动] src/store/queue_wal.rs — 近 90 天共变 7/9 次 (78% · Lift 4.2)，修改前请核实持久化回执字段同步变更。',
    verify: '关联测试：tests/turn_replay.rs（缺少针对 reconcile_turn_queue 的符号级直接单测）。',
    payload: `[AI 接手诊断 · turn_router.rs]
综合接手难度：78/100（证据可用度 95%）
1. 编辑窗口：reconcile_turn_queue (L142-L396) 达 3.8k Token，建议拆分为队列对账与状态归并两段纯函数；
2. 修改联动：与 src/store/queue_wal.rs 共变率 78% (Lift 4.2)，改动消息状态枚举前请同步核对 WAL 回执反序列化；
3. 验证入口：请先在 tests/turn_replay.rs 补齐 reconcile_turn_queue 的直接回归测试再动手重构。`,
  },
  sync: {
    path: 'src/git/worktree_sync.rs',
    sub: '全文 14.2k T · 5 切片 · 最大窗口 2.4k T · 证据可用度 90%',
    tones: { difficulty: 'mid', window: 'mid', coupling: 'mid', patch: 'high', verify: 'low' },
    labels: {
      difficulty: '难度 64',
      window: '窗口 2.4k T',
      coupling: '联动 54%',
      patch: '歧义 79',
      verify: '直接验证',
    },
    badge: {
      difficulty: ['high', '难度 64 · 较难接手'],
      window: ['mid', '窗口 2.4k T · 需关注'],
      coupling: ['mid', '联动 48 · 同模块共变'],
      patch: ['high', '歧义 79 · 重复锚点密集'],
      verify: ['low', '验证 12 · 直接单测覆盖'],
    },
    tags: [
      ['high', '同文件重复锚点 · 19%'],
      ['mid', '大编辑窗口 · 2.4k T'],
      ['low', '直接验证覆盖 · 6 个单测'],
    ],
    fns: [
      ['verify_reference_tx()', 'L88', '2.4k T', 'v-ok', '直接验证'],
      ['collect_staged_tree()', 'L276', '1.6k T', 'v-ok', '直接验证'],
    ],
    coupling: '[同模块联动] src/git/status_snapshot.rs — 近 90 天共变 6/11 次 (54% · Lift 3.1)，直接扇入 5 个文件。',
    verify: '直接验证：同文件含 6 个内联单测 + tests/git_commit_tx.rs 强关联验证。',
    payload: `[AI 接手诊断 · worktree_sync.rs]
综合接手难度：64/100（主要风险：补丁可定位性 79/100）
1. 补丁歧义：L112-L138 与 L294-L320 存在 27 行高度相似的暂存树错误清理块，智能体局部替换时易发生锚点偏移；
2. 建议动作：提取公共清理辅助函数并在编辑时附带函数签名上下文，已有 tests/git_commit_tx.rs 可直接回归验证。`,
  },
  canvas: {
    path: 'src/ui/diff_canvas.rs',
    sub: '全文 12.6k T · 5 切片 · 最大窗口 3.2k T · 证据可用度 88%',
    tones: { difficulty: 'mid', window: 'high', coupling: 'low', patch: 'mid', verify: 'high' },
    labels: {
      difficulty: '难度 52',
      window: '窗口 3.2k T',
      coupling: '联动 22%',
      patch: '歧义 41',
      verify: '未发现入口',
    },
    badge: {
      difficulty: ['mid', '难度 52 · 需关注'],
      window: ['high', '窗口 3.2k T · 超大渲染函数'],
      coupling: ['low', '联动 19 · 边界独立'],
      patch: ['mid', '歧义 41 · 局部样式重复'],
      verify: ['high', '验证 90 · 未发现测试入口'],
    },
    tags: [
      ['high', '未发现关联验证入口'],
      ['high', '超大编辑窗口 · 3.2k T'],
      ['mid', '跨文件重复块 · 28 行'],
    ],
    fns: [
      ['paint_split_hunks()', 'L64', '3.2k T', 'v-bad', '未发现入口'],
      ['compute_line_anchors()', 'L310', '1.1k T', 'v-warn', '邻近测试'],
    ],
    coupling: '[直接扇入] 被 src/ui/review.rs 等 3 个视图模块显式引用，历史跨层共变较低。',
    verify: '暂未发现针对 paint_split_hunks 的直接或关联单测，建议将行号对齐计算抽离为纯数据函数并补测。',
    payload: `[AI 接手诊断 · diff_canvas.rs]
综合接手难度：52/100（主要风险：超大窗口 + 缺直接验证入口）
1. paint_split_hunks (L64-L298) 混合了差异分块计算与 GPUI 绘制逻辑（3.2k T），且无自动化单测保护；
2. 建议先抽离纯计算函数 build_hunk_rows() 并补充边界行号单测，再调整渲染布局。`,
  },
  indexer: {
    path: 'src/search/indexer.rs',
    sub: '全文 9.8k T · 4 切片 · 最大窗口 780 T · 证据可用度 96%',
    tones: { difficulty: 'low', window: 'low', coupling: 'low', patch: 'low', verify: 'low' },
    labels: {
      difficulty: '难度 21',
      window: '窗口 780 T',
      coupling: '联动 15%',
      patch: '歧义 08',
      verify: '直接验证',
    },
    badge: {
      difficulty: ['low', '难度 21 · 易接手'],
      window: ['low', '窗口 780 T · 局部性极佳'],
      coupling: ['low', '联动 15 · 低耦合模块'],
      patch: ['low', '歧义 08 · 无重复锚点'],
      verify: ['low', '验证 0 · 符号级直接覆盖'],
    },
    tags: [['low', '结构清晰 · AI 易接手']],
    fns: [
      ['match_prefix_tokens()', 'L45', '780 T', 'v-ok', '直接验证'],
      ['rank_workspace_hits()', 'L138', '620 T', 'v-ok', '直接验证'],
    ],
    coupling: '近 90 天修改集中在本模块内部，无隐式跨层联动，适合直接并行派发智能体独立迭代。',
    verify: '直接验证：同文件 9 个单测覆盖空查询、大小写折叠与离线缓存分片检索。',
    payload: `[AI 接手诊断 · indexer.rs]
综合接手难度：21/100（易接手 · 证据充分）
单函数最大窗口仅 780 Token，无重复锚点，且具备完整的符号级直接单测，可直接交由后台协助会话独立修改并自动回归。`,
  },
  wal: {
    path: 'src/store/queue_wal.rs',
    sub: '全文 8.4k T · 3 切片 · 最大窗口 1.5k T · 证据可用度 94%',
    tones: { difficulty: 'mid', window: 'mid', coupling: 'high', patch: 'low', verify: 'low' },
    labels: {
      difficulty: '难度 46',
      window: '窗口 1.5k T',
      coupling: '联动 78%',
      patch: '歧义 12',
      verify: '强关联测试',
    },
    badge: {
      difficulty: ['mid', '难度 46 · 需关注'],
      window: ['mid', '窗口 1.5k T · 适中'],
      coupling: ['high', '联动 76 · 核心状态契约'],
      patch: ['low', '歧义 12 · 锚点唯一'],
      verify: ['low', '验证 25 · 强关联测试'],
    },
    tags: [
      ['high', '跨层核心扇入 · 9 文件引用'],
      ['low', '原子替换与崩溃恢复测试齐备'],
    ],
    fns: [
      ['commit_atomic_batch()', 'L92', '1.5k T', 'v-ok', '直接验证'],
      ['recover_scheduled_heads()', 'L214', '1.1k T', 'v-ok', '强关联测试'],
    ],
    coupling: '[跨层联动] 与 src/session/turn_router.rs 及调度恢复模块存在强契约共变，直接扇入 9 个文件。',
    verify: '验证入口：tests/schedule_recovery.rs 覆盖写入失败回滚与重启续跑。',
    payload: `[AI 接手诊断 · queue_wal.rs]
综合接手难度：46/100（主要关注：跨层扇入与序列化契约）
9 个模块直接引用这个文件，turn_router.rs 也经常和它一起改动。修改存储结构后，请运行 tests/schedule_recovery.rs。`,
  },
  guard: {
    path: 'migrations/legacy_schema.sql',
    sub: '全文 6.1k T · 3 切片 · 纯声明文件 · 证据可用度 45%',
    tones: { difficulty: 'na', window: 'na', coupling: 'na', patch: 'low', verify: 'na' },
    labels: {
      difficulty: '历史不足',
      window: '结构识别有限',
      coupling: '历史不足',
      patch: '歧义 10',
      verify: '不适用',
    },
    badge: {
      difficulty: ['na', '样本不足 · 中性灰呈现'],
      window: ['na', 'L1 文本 · 不冒充函数窗口'],
      coupling: ['na', '提交不足 · 不伪造 0 风险'],
      patch: ['low', '歧义 10 · 锚点清晰'],
      verify: ['na', '非生产代码 · 不计分'],
    },
    tags: [['mid', '历史不足 · 不伪造低风险绿灯']],
    fns: [['（无函数级 AST 窗口，按阅读切片保守评估）', 'L1', '6.1k T', 'v-warn', '不适用']],
    coupling: '近 90 天有效提交少于最小共变阈值，面板保持中性灰玻璃底并标注「历史不足」，避免误导。',
    verify: '非生产逻辑脚本不纳入测试入口扣分。',
    payload: `[AI 接手诊断 · legacy_schema.sql]
数据状态：历史不足 / L1 文本级解析
yi-code 不会在缺乏 AST 或 Git 历史样本时伪造 0 分低风险绿灯，而是如实标注证据覆盖度（45%），提示人工核对迁移顺序。`,
  },
};

let activeMetric = 'difficulty';
let activeFile = 'router';

const metricButtons = [...document.querySelectorAll('.metric-btn')];
const treemapTiles = [...document.querySelectorAll('.tile')];
const togglePayloadBtn = byId('toggle-payload');
const payloadBox = byId('diag-payload');

function renderInsights() {
  metricButtons.forEach(btn => {
    btn.setAttribute('aria-pressed', String(btn.dataset.metric === activeMetric));
  });

  treemapTiles.forEach(tile => {
    const key = tile.dataset.file;
    const info = insightsFiles[key];
    if (!info) return;
    tile.dataset.tone = info.tones[activeMetric];
    tile.setAttribute('aria-pressed', String(key === activeFile));
    const valNode = tile.querySelector('[data-tile-val]');
    if (valNode) valNode.textContent = info.labels[activeMetric];
  });

  const file = insightsFiles[activeFile];
  if (!file) return;
  byId('diag-file-path').textContent = file.path;
  byId('diag-file-sub').textContent = file.sub;

  const [badgeTone, badgeText] = file.badge[activeMetric];
  const scoreBadge = byId('diag-score-badge');
  scoreBadge.dataset.tone = badgeTone;
  scoreBadge.textContent = badgeText;

  const tagsContainer = byId('diag-tags');
  tagsContainer.replaceChildren(
    ...file.tags.map(([sev, text]) => {
      const span = document.createElement('span');
      span.className = `etag ${sev}`;
      span.textContent = text;
      return span;
    })
  );

  const fnContainer = byId('diag-fns');
  fnContainer.replaceChildren(
    ...file.fns.map(([name, line, tokens, cls, ver]) => {
      const li = document.createElement('li');
      const code = document.createElement('code');
      code.textContent = `${name} `;
      const small = document.createElement('small');
      small.textContent = line;
      code.append(small);

      const right = document.createElement('span');
      right.textContent = `${tokens} · `;
      const em = document.createElement('em');
      em.className = cls;
      em.textContent = ver;
      right.append(em);

      li.append(code, right);
      return li;
    })
  );

  byId('diag-coupling').textContent = file.coupling;
  byId('diag-verify').textContent = file.verify;
  payloadBox.textContent = file.payload;
}

metricButtons.forEach(btn => {
  btn.addEventListener('click', () => {
    activeMetric = btn.dataset.metric;
    renderInsights();
  });
});

treemapTiles.forEach(tile => {
  tile.addEventListener('click', () => {
    activeFile = tile.dataset.file;
    renderInsights();
  });
});

togglePayloadBtn.addEventListener('click', () => {
  const open = payloadBox.hidden;
  payloadBox.hidden = !open;
  togglePayloadBtn.setAttribute('aria-expanded', String(open));
});

renderInsights();

/* 独立引擎与 CLI / 调度代码示例切换与复制 */
const snippets = {
  batch: byId('snippet-code').textContent,
  headless: `# 在一个终端中运行独立引擎
yi serve

# 在另一个终端中查看会话并连接工作台
yi session list --json
yi-code --connect`,
  skill: `# 使用 PowerShell 在指定工作区创建定时任务
yi workspace list --json
$ws = Read-Host '输入工作区 ID'
yi schedule save --name '晨间巡检' --cron '0 9 * * 1-5' --agent codex --workspace $ws --text '汇总昨日提交，列出需要补测试的文件' --json`,
};

const snippetBtns = [...document.querySelectorAll('[data-snippet]')];
const snippetCode = byId('snippet-code');
const copyLabel = byId('copy-label');

snippetBtns.forEach(btn => {
  btn.addEventListener('click', () => {
    const key = btn.dataset.snippet;
    snippetBtns.forEach(b => b.setAttribute('aria-pressed', String(b === btn)));
    if (snippets[key]) snippetCode.textContent = snippets[key];
    if (copyLabel) copyLabel.textContent = '复制';
  });
});

async function copyTextWithFeedback(text, labelEl, defaultText) {
  if (!text || !navigator.clipboard) return;
  try {
    await navigator.clipboard.writeText(text);
    labelEl.textContent = '已复制';
    setTimeout(() => {
      labelEl.textContent = defaultText;
    }, 1800);
  } catch {
    labelEl.textContent = '复制失败';
  }
}

byId('copy-snippet').addEventListener('click', () => {
  copyTextWithFeedback(snippetCode.textContent, copyLabel, '复制');
});

for (const btn of document.querySelectorAll('[data-copy-target]')) {
  btn.addEventListener('click', () => {
    const target = byId(btn.dataset.copyTarget);
    if (target) copyTextWithFeedback(target.textContent, btn, '复制');
  });
}
