'use strict';
// Sound, text copied on the PC, and the file screen.
window.Share = (() => {
  const $ = id => document.getElementById(id);
  const video = $('screen'), soundButton = $('sound');
  const toast = $('toast'), sheet = $('sheet'), list = $('sheet-list');

  let channel = null;

  function send(message) {
    if (channel && channel.readyState === 'open') channel.send(JSON.stringify(message));
    else return false;
    return true;
  }

  // ---- Sound -------------------------------------------------------------

  // Browsers only let a page make noise after a touch, so the choice is
  // remembered and applied at the next one.
  const wantsSound = () => localStorage.getItem('t2sound') === '1';

  function setSound(on) {
    video.muted = !on;
    if (on) video.play().catch(() => { video.muted = true; video.play().catch(() => {}); showSound(); });
    showSound();
  }

  function showSound() {
    soundButton.classList.toggle('on', !video.muted);
    soundButton.querySelector('span').textContent = video.muted ? '소리' : '소리 켬';
  }

  soundButton.addEventListener('click', () => {
    const on = video.muted;
    localStorage.setItem('t2sound', on ? '1' : '');
    setSound(on);
  });

  function unmuteOnTouch(e) {
    if (e.target.closest && e.target.closest('#sound')) return;
    if (wantsSound() && video.muted && video.srcObject) setSound(true);
  }
  document.addEventListener('touchend', unmuteOnTouch, true);
  document.addEventListener('click', unmuteOnTouch, true);

  // ---- Text copied on the PC ---------------------------------------------

  let parts = [], lastClip = '', toastTimer = 0;

  // Must run inside the tap: without HTTPS only the old copy command exists.
  function copy(text) {
    if (window.isSecureContext && navigator.clipboard) {
      navigator.clipboard.writeText(text).then(() => note('복사했어요'), () => note('복사하지 못했어요'));
      return;
    }
    const area = document.createElement('textarea');
    area.value = text;
    area.readOnly = true;
    area.style.cssText = 'position:fixed;top:0;left:0;opacity:0;font-size:16px;-webkit-user-select:text;user-select:text';
    document.body.append(area);
    area.focus({ preventScroll: true });
    area.select();
    area.setSelectionRange(0, text.length);
    const done = document.execCommand('copy');
    area.remove();
    note(done ? '복사했어요' : '복사하지 못했어요');
  }

  function note(text, clip) {
    $('toast-text').textContent = text;
    $('toast-copy').hidden = !clip;
    toast.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { toast.hidden = true; }, clip ? 8000 : 1800);
  }

  function received(m) {
    if (localStorage.getItem('t2opt-clip') === '0') return;
    if (m.i === 0) parts = [];
    parts[m.i] = m.text;
    if (m.i !== m.n - 1) return;
    lastClip = parts.join('');
    parts = [];
    $('clip-again').hidden = false;
    const preview = lastClip.replace(/\s+/g, ' ').trim();
    note(`PC에서 복사: ${preview.length > 40 ? `${preview.slice(0, 40)}…` : preview}`, true);
  }

  $('toast-copy').addEventListener('click', () => copy(lastClip));
  $('clip-again').addEventListener('click', () => { $('extras').hidden = true; copy(lastClip); });
  toast.addEventListener('mousedown', e => e.preventDefault());

  // ---- Files -------------------------------------------------------------

  let secret = '', skew = 0, roots = [], root = 0, path = [], busy = false;

  // The secret arrived over the encrypted data channel and is never sent back:
  // each request carries a signature for one action and path, valid briefly.
  function signed(action, parts, name = '', seconds = 120) {
    const p = parts.join('/');
    const e = Math.floor(Date.now() / 1000 + skew) + seconds;
    const n = [...crypto.getRandomValues(new Uint8Array(8))].map(b => b.toString(16).padStart(2, '0')).join('');
    const s = T2Hash.hmac(secret, [action, root, p, name, e, n].join('\n'));
    return new URLSearchParams({ r: root, p, ...(name && { name }), e, n, s }).toString();
  }

  function size(bytes) {
    if (bytes < 1024) return `${bytes}B`;
    const units = ['KB', 'MB', 'GB', 'TB'];
    let value = bytes, unit = -1;
    do { value /= 1024; unit++; } while (value >= 1024 && unit < units.length - 1);
    return `${value < 10 ? value.toFixed(1) : Math.round(value)}${units[unit]}`;
  }

  function message(text) {
    const li = document.createElement('li');
    li.className = 'empty';
    li.textContent = text;
    list.replaceChildren(li);
  }

  function row(entry) {
    const li = document.createElement('li');
    const item = document.createElement(entry.dir ? 'button' : 'a');
    if (entry.dir) {
      item.addEventListener('click', () => { path.push(entry.name); load(); });
    } else {
      const target = [...path, entry.name];
      const chosen = root;
      // Signed at the moment of the tap, so the link is always fresh.
      item.addEventListener('click', () => {
        root = chosen;
        item.href = `/files/get?${signed('get', target, '', 600)}`;
      });
      item.href = '#';
      item.download = entry.name;
      // A home screen app has no back button: never navigate away from it.
      item.target = '_blank';
      item.rel = 'noopener';
    }
    const icon = document.createElement('i');
    icon.className = entry.dir ? 'folder' : 'file';
    const name = document.createElement('span');
    name.textContent = entry.name;
    const detail = document.createElement('small');
    detail.textContent = entry.dir ? '›' : size(entry.size);
    item.append(icon, name, detail);
    li.append(item);
    return li;
  }

  async function load() {
    $('sheet-back').hidden = !path.length;
    $('sheet-title').textContent = path.length ? path[path.length - 1] : '파일';
    $('sheet-roots').replaceChildren(...roots.map((name, i) => {
      const chip = document.createElement('button');
      chip.textContent = name;
      chip.classList.toggle('on', i === root);
      chip.addEventListener('click', () => { root = i; path = []; load(); });
      return chip;
    }));
    $('sheet-upload-label').hidden = !roots.length;
    if (!roots.length) { message('PC의 T2Remote 창에서 공유할 폴더를 추가해 주세요.'); return; }
    try {
      const response = await fetch(`/files/list?${signed('list', path)}`, { cache: 'no-store' });
      if (response.status === 403) { message('시간이 지나 닫혔어요. ‘파일’을 다시 눌러 주세요.'); return; }
      if (!response.ok) { message('이 폴더를 열 수 없어요.'); return; }
      const { entries } = await response.json();
      if (entries.length) list.replaceChildren(...entries.map(row));
      else message('비어 있어요.');
    } catch {
      message('PC에 연결할 수 없어요.');
    }
  }

  function put(file, label) {
    return new Promise(resolve => {
      const request = new XMLHttpRequest();
      request.open('PUT', `/files/put?${signed('put', path, file.name)}`);
      request.upload.onprogress = e => {
        if (!e.lengthComputable) return;
        $('sheet-progress').firstElementChild.style.width = `${100 * e.loaded / e.total}%`;
        $('sheet-progress').lastElementChild.textContent = `${label} ${Math.round(100 * e.loaded / e.total)}%`;
      };
      request.onload = () => resolve(request.status === 200);
      request.onerror = () => resolve(false);
      request.send(file);
    });
  }

  $('sheet-upload').addEventListener('change', async e => {
    const files = [...e.target.files];
    e.target.value = '';
    if (busy || !files.length) return;
    busy = true;
    $('sheet-progress').hidden = false;
    let failed = 0;
    for (const [i, file] of files.entries()) {
      if (!await put(file, `${i + 1}/${files.length}`)) failed++;
    }
    busy = false;
    $('sheet-progress').hidden = true;
    note(failed ? `${failed}개를 보내지 못했어요` : `${files.length}개를 PC에 저장했어요`);
    load();
  });

  $('files').addEventListener('click', () => {
    if (!send({ t: 'files' })) note('PC에 연결된 뒤에 열 수 있어요');
  });
  $('sheet-back').addEventListener('click', () => { path.pop(); load(); });
  $('sheet-close').addEventListener('click', () => { sheet.hidden = true; });

  function opened(m) {
    secret = m.token;
    skew = m.now - Date.now() / 1000;
    roots = m.roots;
    if (root >= roots.length) { root = 0; path = []; }
    sheet.hidden = false;
    load();
  }

  return {
    connect(dataChannel) {
      channel = dataChannel;
      channel.addEventListener('message', e => {
        const m = JSON.parse(e.data);
        if (m.t === 'clip') received(m);
        else if (m.t === 'files') opened(m);
      });
    },
    // A new connection starts silent; the next touch turns sound back on.
    mute() { video.muted = true; showSound(); },
    close() { sheet.hidden = true; toast.hidden = true; },
  };
})();
