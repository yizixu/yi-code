const byId = id => document.getElementById(id);

async function readRelease(path, platform, notes, links) {
  const response = await fetch(path, { cache: 'no-store' });
  if (response.status === 404) {
    byId(notes).textContent = '首个版本发布后，可在这里下载安装包并查看更新说明。';
    for (const link of document.querySelectorAll(links)) {
      link.textContent = `${platform} 版尚未发布`;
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
  const date = document.querySelector('time');
  date.dateTime = release.published_at;
  date.textContent = new Date(release.published_at).toLocaleDateString('zh-CN');
  for (const link of document.querySelectorAll('[data-download]')) {
    link.href = `./${installer.file}`;
    link.download = installer.file;
  }
}
loadRelease().catch(() => {
  byId('notes').textContent = '暂时无法获取发布包，请刷新页面重试。';
  for (const link of document.querySelectorAll('[data-download]')) {
    link.textContent = '下载暂不可用';
  }
});

async function loadMacRelease() {
  const release = await readRelease('./mac.json', 'Mac', 'mac-notes', '[data-mac]');
  if (!release) return;
  if (!/^\d+\.\d+\.\d+$/.test(release.version) ||
      release.file !== `yi-code-${release.version}-macos-intel.dmg` ||
      !/^[a-f0-9]{64}$/.test(release.sha256) || !(release.size > 0)) {
    throw new Error('无效的 Mac 发布清单');
  }
  byId('mac-notes').textContent = release.notes;
  byId('mac-version').textContent = `v${release.version} 预览版`;
  byId('mac-announcement').textContent = `Mac v${release.version} 预览版`;
  byId('mac-size').textContent = `Intel · DMG · ${(release.size / 1024 / 1024).toFixed(1)} MiB`;
  byId('mac-hash').textContent = release.sha256;
  byId('mac-checksum').hidden = false;
  for (const link of document.querySelectorAll('[data-mac]')) {
    link.href = `./${release.file}`;
    link.download = release.file;
  }
}
loadMacRelease().catch(() => {
  byId('mac-notes').textContent = '暂时无法获取 Mac 发布包，请刷新页面重试。';
  for (const link of document.querySelectorAll('[data-mac]')) {
    link.textContent = 'Mac 下载暂不可用';
  }
});

const menu = byId('menu');
function setMenu(open) {
  menu.setAttribute('aria-expanded', String(open));
  byId('nav').classList.toggle('open', open);
}
document.addEventListener('click', event => {
  setMenu(menu.contains(event.target) && menu.getAttribute('aria-expanded') === 'false');
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && menu.getAttribute('aria-expanded') === 'true') {
    setMenu(false);
    menu.focus();
  }
});

const shots = [...document.querySelectorAll('#zoom img')];
const scenes = document.querySelectorAll('.scenes button');
let current = 0;
let timer;

function selectScene(index) {
  current = index;
  shots.forEach((shot, i) => {
    shot.hidden = i !== index;
    scenes[i].setAttribute('aria-pressed', String(i === index));
  });
}

function pause() {
  clearInterval(timer);
  timer = undefined;
  byId('playback').textContent = current === shots.length - 1 ? '重新播放' : '播放演示';
}

function play() {
  pause();
  if (current === shots.length - 1) selectScene(0);
  byId('playback').textContent = '暂停演示';
  timer = setInterval(() => {
    selectScene(current + 1);
    if (current === shots.length - 1) pause();
  }, 5500);
}

for (const buttons of [scenes, document.querySelectorAll('.hotspots button')]) {
  buttons.forEach((button, index) => button.addEventListener('click', () => {
    selectScene(index);
    pause();
  }));
}
byId('watch').addEventListener('click', () => {
  selectScene(0);
  play();
});
byId('playback').addEventListener('click', () => timer ? pause() : play());
byId('next').addEventListener('click', () => {
  selectScene((current + 1) % shots.length);
  pause();
});

const viewer = byId('viewer');
byId('zoom').addEventListener('click', () => {
  pause();
  const enlarged = viewer.querySelector('.enlarged');
  enlarged.replaceChildren(shots[current].cloneNode());
  viewer.showModal();
  enlarged.scrollLeft = Math.max(0, enlarged.scrollWidth * 0.42 - enlarged.clientWidth / 2);
  enlarged.scrollTop = 0;
});
viewer.addEventListener('click', event => {
  if (event.target === viewer) viewer.close();
});
