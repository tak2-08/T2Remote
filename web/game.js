'use strict';
// The game layout: the PC picture as large as it gets, a controller below it.
// The same controls act as an Xbox controller or as keys and a mouse.
window.Game = (() => {
  const $ = id => document.getElementById(id);
  const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
  const root = $('game'), menu = $('game-menu'), picker = $('key-picker');

  // ---- Keys -------------------------------------------------------------

  // Label and scan code; 0x80 marks the "extended" ones.
  const KEYS = { esc: ['Esc', 0x01], tab: ['Tab', 0x0f], caps: ['Caps', 0x3a], shift: ['Shift', 0x2a], ctrl: ['Ctrl', 0x1d],
    alt: ['Alt', 0x38], space: ['Space', 0x39], enter: ['Enter', 0x1c], back: ['⌫', 0x0e], grave: ['`', 0x29],
    up: ['↑', 0xc8], down: ['↓', 0xd0], left: ['←', 0xcb], right: ['→', 0xcd] };
  [...'1234567890'].forEach((k, i) => { KEYS[k] = [k, 0x02 + i]; });
  for (const [row, first] of [['qwertyuiop', 0x10], ['asdfghjkl', 0x1e], ['zxcvbnm', 0x2c]]) {
    [...row].forEach((k, i) => { KEYS[k] = [k.toUpperCase(), first + i]; });
  }
  for (let i = 1; i <= 12; i++) KEYS[`f${i}`] = [`F${i}`, i <= 10 ? 0x3a + i : 0x4c + i];
  const MOUSE = { m1: ['좌클릭', 1], m2: ['우클릭', 2], m3: ['휠 클릭', 4] };
  const WHEEL = { wu: ['휠 ↑', 120], wd: ['휠 ↓', -120] };
  const labelOf = bind => (KEYS[bind] || MOUSE[bind] || WHEEL[bind] || ['–'])[0];

  const PRESETS = {
    wasd: { su: 'w', sd: 's', sl: 'a', sr: 'd', a: 'space', b: 'ctrl', x: 'r', y: 'e', lb: 'shift', rb: 'f', lt: 'm2', rt: 'm1',
      l3: 'c', r3: 'v', view: 'tab', menu: 'esc', up: '1', right: '2', down: '3', left: '4' },
    arrows: { su: 'up', sd: 'down', sl: 'left', sr: 'right', a: 'z', b: 'x', x: 'a', y: 's', lb: 'q', rb: 'w', lt: 'shift', rt: 'space',
      l3: 'c', r3: 'enter', view: 'tab', menu: 'esc', up: 'up', right: 'right', down: 'down', left: 'left' },
  };
  // XInput's button bits.
  const BITS = { up: 1, down: 2, left: 4, right: 8, menu: 0x10, view: 0x20, l3: 0x40, r3: 0x80, lb: 0x100, rb: 0x200, guide: 0x400,
    a: 0x1000, b: 0x2000, x: 0x4000, y: 0x8000 };

  // ---- Settings: some for the tablet, some for each game -------------------

  const read = (key, fallback) => { try { return JSON.parse(localStorage.getItem(key)) ?? fallback; } catch { return fallback; } };
  const common = { size: 1, alpha: 0.7, over: false, vibrate: true, ...read('t2pad', {}) };
  const saveCommon = () => localStorage.setItem('t2pad', JSON.stringify(common));
  let profileId = '', profile = {};
  function useProfile(id) {
    profileId = id;
    profile = { preset: 'wasd', speed: 1, binds: {}, ...read(`t2game:${id}`, {}) };
  }
  const saveProfile = () => { if (profileId) localStorage.setItem(`t2game:${profileId}`, JSON.stringify(profile)); };
  const bindOf = control => profile.binds[control] ?? PRESETS[profile.preset][control];

  // ---- State ------------------------------------------------------------

  let host = null, channel = null, on = false, automatic = false, placed = null, editing = '';
  let driver = null, front = { id: '', title: '', game: false, elevated: false, cursor: true };
  const dismissed = new Set();
  const style = () => (profile.style ?? 'pad') === 'pad' && driver ? 'pad' : 'keys';

  // Every finger holds a set of controls; short taps are stretched so a game
  // that looks 30 times a second still sees them.
  const SHORTEST = 45;
  const fingers = new Map(), since = new Map(), linger = new Map();
  const sticks = { ls: { x: 0, y: 0 }, rs: { x: 0, y: 0 } };
  const total = { x: 0, y: 0, wheel: 0 };
  let sequence = [0, 0], timer = 0, quiet = 0, down = new Set();

  function refresh() {
    const now = performance.now(), held = new Set();
    for (const set of fingers.values()) for (const c of set) held.add(c);
    for (const c of down) {
      if (!held.has(c) && now - since.get(c) < SHORTEST) linger.set(c, since.get(c) + SHORTEST);
    }
    for (const [c, until] of linger) if (now < until) held.add(c); else linger.delete(c);
    for (const c of held) {
      if (down.has(c)) continue;
      since.set(c, now);
      const turn = style() === 'keys' && WHEEL[bindOf(c)];
      if (turn) total.wheel += turn[1];
    }
    for (const c of new Set([...held, ...down])) {
      if (held.has(c) !== down.has(c)) root.querySelector(`[data-c="${c}"]`)?.classList.toggle('down', held.has(c));
    }
    down = held;
  }

  // ---- Sending ----------------------------------------------------------

  function padPacket() {
    const v = new DataView(new ArrayBuffer(15));
    let bits = 0;
    for (const c of down) bits |= BITS[c] || 0;
    // Games ignore small deflections; start just inside that zone.
    const axis = (stick, k) => {
      const size = Math.hypot(stick.x, stick.y);
      if (size < 0.06) return 0;
      const wanted = 0.14 + 0.86 * Math.min(1, (size - 0.06) / 0.9);
      return Math.round(clamp(stick[k] / size * wanted, -1, 1) * 32767);
    };
    v.setUint8(0, 1);
    v.setUint16(1, ++sequence[0], true);
    v.setUint16(3, bits, true);
    v.setUint8(5, down.has('lt') ? 255 : 0);
    v.setUint8(6, down.has('rt') ? 255 : 0);
    v.setInt16(7, axis(sticks.ls, 'x'), true);
    v.setInt16(9, -axis(sticks.ls, 'y'), true);
    v.setInt16(11, axis(sticks.rs, 'x'), true);
    v.setInt16(13, -axis(sticks.rs, 'y'), true);
    return v.buffer;
  }

  function keyPacket() {
    const codes = new Set();
    let mouse = 0;
    if (style() === 'keys') {
      const { x, y } = sticks.ls;
      const active = [...down];
      if (Math.hypot(x, y) > 0.3) {
        // Eight directions: a key joins when its axis is more than 22.5° in.
        const size = Math.hypot(x, y) * 0.38;
        if (y < -size) active.push('su'); else if (y > size) active.push('sd');
        if (x < -size) active.push('sl'); else if (x > size) active.push('sr');
      }
      for (const c of active) {
        const bind = bindOf(c);
        if (KEYS[bind]) codes.add(KEYS[bind][1]);
        else if (MOUSE[bind]) mouse |= MOUSE[bind][1];
      }
    }
    const list = [...codes].slice(0, 16);
    const v = new DataView(new ArrayBuffer(16 + list.length));
    v.setUint8(0, 2);
    v.setUint16(1, ++sequence[1], true);
    v.setInt32(3, Math.trunc(total.x), true);
    v.setInt32(7, Math.trunc(total.y), true);
    v.setInt32(11, total.wheel, true);
    v.setUint8(15, mouse);
    list.forEach((code, i) => v.setUint8(16 + i, code));
    return v.buffer;
  }

  const active = () => down.size > 0 || Object.values(sticks).some(s => s.x || s.y);

  function transmit() {
    // A full queue means the link is stuck: newer state will follow anyway.
    if (channel?.readyState !== 'open' || channel.bufferedAmount > 2000) return;
    if (style() === 'pad') channel.send(padPacket());
    channel.send(keyPacket());
  }

  // Send at once, then repeat: packets may get lost, and the PC lets go of
  // everything when it hears nothing.
  function push() {
    refresh();
    transmit();
    quiet = 0;
    if (!timer) timer = setInterval(repeat, 16);
  }

  function repeat() {
    refresh();
    transmit();
    if (active()) quiet = 0;
    else if (++quiet > 8) { clearInterval(timer); timer = 0; }
  }

  function letGo() {
    fingers.clear(); linger.clear();
    for (const s of Object.values(sticks)) s.x = s.y = 0;
    for (const c of down) since.set(c, 0);
    root.querySelectorAll('.stick').forEach(el => moveKnob(el, 0, 0, false));
    push();
  }

  // Camera: true mouse motion, in PC pixels.
  function look(dx, dy) {
    const k = 1.6 * profile.speed;
    total.x += dx * k; total.y += dy * k;
    push();
  }

  // ---- Controls ---------------------------------------------------------

  function element(className, parent, control) {
    const el = document.createElement('div');
    el.className = className;
    if (control) el.dataset.c = control;
    parent.append(el);
    return el;
  }

  function touch(el, start, move, end) {
    const mine = new Set();
    el.addEventListener('pointerdown', e => {
      e.preventDefault();
      try { el.setPointerCapture(e.pointerId); } catch {}
      if (editing) { chooseKey(e); return; }
      mine.add(e.pointerId);
      start(e);
    });
    el.addEventListener('pointermove', e => { if (mine.has(e.pointerId)) move(e); });
    for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
      el.addEventListener(type, e => { if (mine.delete(e.pointerId)) end(e); });
    }
    el.addEventListener('touchstart', e => e.preventDefault(), { passive: false });
    el.addEventListener('contextmenu', e => e.preventDefault());
  }

  const tick = () => { if (common.vibrate) navigator.vibrate?.(8); };

  function button(control, glyph, className = '') {
    const el = element(`key ${className}`, root, control);
    el.innerHTML = `<b>${glyph}</b><small></small>`;
    touch(el, e => { fingers.set(e.pointerId, new Set([control])); tick(); push(); }, () => {},
      e => { fingers.delete(e.pointerId); push(); });
    return el;
  }

  // A finger may slide from one button of a group to the next.
  function group(name, controls, pick) {
    const el = element(`group ${name}`, root);
    for (const [control, glyph] of controls) element('key', el, control).innerHTML = `<b>${glyph}</b><small></small>`;
    const set = e => {
      const box = el.getBoundingClientRect();
      const next = pick((e.clientX - box.left) / box.width * 2 - 1, (e.clientY - box.top) / box.height * 2 - 1);
      const last = fingers.get(e.pointerId);
      if (last && last.size === next.length && next.every(c => last.has(c))) return;
      fingers.set(e.pointerId, new Set(next));
      if (next.length) tick();
      push();
    };
    touch(el, set, set, e => { fingers.delete(e.pointerId); push(); });
    return el;
  }

  function moveKnob(el, x, y, held) {
    el.style.setProperty('--x', x);
    el.style.setProperty('--y', y);
    el.style.setProperty('--turn', `${Math.atan2(y, x)}rad`);
    el.style.setProperty('--push', Math.min(1, Math.hypot(x, y)));
    el.classList.toggle('held', held);
  }

  // The centre is where the thumb lands, so nobody has to look for it.
  function stick(name, pressControl) {
    const el = element('stick', root, name);
    el.innerHTML = '<i></i><span></span>';
    let owner = null, cx = 0, cy = 0, reach = 1, began = 0, lastTap = 0, far = 0;
    touch(el, e => {
      if (owner !== null) return;
      owner = e.pointerId;
      const box = el.getBoundingClientRect();
      reach = box.width * 0.36;
      const mx = box.left + box.width / 2, my = box.top + box.height / 2;
      const off = Math.hypot(e.clientX - mx, e.clientY - my), slack = box.width * 0.2;
      const k = off > slack ? slack / off : 1;
      cx = mx + (e.clientX - mx) * k; cy = my + (e.clientY - my) * k;
      far = 0;
      began = e.timeStamp;
      // Second quick tap: the stick is pressed in for as long as it is held.
      if (e.timeStamp - lastTap < 280) fingers.set(e.pointerId, new Set([pressControl]));
      steer(e);
    }, e => { if (e.pointerId === owner) steer(e); }, e => {
      if (e.pointerId !== owner) return;
      owner = null;
      lastTap = e.timeStamp - began < 200 && far < 0.3 ? e.timeStamp : 0;
      fingers.delete(e.pointerId);
      sticks[name].x = sticks[name].y = 0;
      moveKnob(el, 0, 0, false);
      push();
    });
    function steer(e) {
      if (name === 'rs' && style() === 'keys') return;
      let x = (e.clientX - cx) / reach, y = (e.clientY - cy) / reach;
      const size = Math.hypot(x, y);
      if (size > 1) { x /= size; y /= size; }
      far = Math.max(far, size);
      sticks[name].x = x; sticks[name].y = y;
      moveKnob(el, x, y, true);
      push();
    }
    return el;
  }

  const icon = d => `<svg viewBox="0 0 24 24">${d}</svg>`;
  const parts = {
    lt: button('lt', 'LT', 'trigger'), lb: button('lb', 'LB', 'shoulder'),
    rt: button('rt', 'RT', 'trigger'), rb: button('rb', 'RB', 'shoulder'),
    ls: stick('ls', 'l3'), rs: stick('rs', 'r3'),
    dpad: group('dpad', [['up', '▲'], ['right', '▶'], ['down', '▼'], ['left', '◀']], (x, y) => {
      if (Math.hypot(x, y) < 0.2) return [];
      const angle = Math.round(Math.atan2(y, x) / (Math.PI / 4));
      return { 0: ['right'], 1: ['right', 'down'], 2: ['down'], 3: ['down', 'left'], 4: ['left'], [-4]: ['left'],
        [-3]: ['left', 'up'], [-2]: ['up'], [-1]: ['up', 'right'] }[angle];
    }),
    face: group('face', [['y', 'Y'], ['b', 'B'], ['a', 'A'], ['x', 'X']],
      (x, y) => [Math.abs(x) > Math.abs(y) ? (x > 0 ? 'b' : 'x') : (y > 0 ? 'a' : 'y')]),
    view: button('view', icon('<rect x="4" y="4" width="11" height="11" rx="2"/><path d="M9 19h8a2 2 0 0 0 2-2V9"/>'), 'small'),
    guide: button('guide', icon('<circle cx="12" cy="12" r="8.5"/><path d="M8 7.5l8 9M16 7.5l-8 9"/>'), 'small'),
    menu: button('menu', icon('<path d="M5 7.5h14M5 12h14M5 16.5h14"/>'), 'small'),
    l3: button('l3', 'L3', 'small'), r3: button('r3', 'R3', 'small'),
    gear: element('key small gear', root),
  };
  parts.gear.innerHTML = '<svg viewBox="0 0 24 24"><path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/></svg>';
  parts.gear.setAttribute('role', 'button');
  parts.gear.setAttribute('aria-label', '게임 패드 설정');
  parts.gear.addEventListener('click', () => { showMenu(); host.toggleMenu(menu); });
  // With keys, the right stick's place is a pad that turns the camera.
  const lookPad = element('look', root);
  lookPad.innerHTML = '<span>시점</span>';
  const looks = new Map();
  touch(lookPad, e => { looks.set(e.pointerId, [e.clientX, e.clientY]); lookPad.classList.add('held'); }, e => {
    const last = looks.get(e.pointerId);
    looks.set(e.pointerId, [e.clientX, e.clientY]);
    look(e.clientX - last[0], e.clientY - last[1]);
  }, e => { looks.delete(e.pointerId); if (!looks.size) lookPad.classList.remove('held'); });

  // ---- Layout -----------------------------------------------------------

  // `area`: the free space under the picture. Three shapes: a whole controller
  // when it fits, one row when only a strip is left, and otherwise a
  // translucent controller over the lower corners of the picture.
  function shape(area) {
    const free = area.bottom - area.top, W = area.right - area.left;
    if (!common.over && free >= 300) return 'tall';
    if (!common.over && free >= 104 && W >= 860) return 'strip';
    return 'over';
  }

  function place(area) {
    placed = area;
    const kind = shape(area), W = area.right - area.left, keys = style() === 'keys';
    const at = {};
    const put = (name, x, y, w, h = w) => { at[name] = [area.left + x, y, w, h]; };
    if (kind === 'strip') {
      // Wide enough for both clusters and three buttons between them.
      const middle = 3 * 56 + 28;
      const h = Math.min(area.bottom - area.top - 10, 190 * common.size, (W - middle - 24) / 5.92), y = area.top + (area.bottom - area.top - h) / 2 + 2, gap = h * 0.12;
      const side = Math.min(h * 0.72, 92), half = (h - 6) / 2;
      put('ls', 12, y, h); put('dpad', 12 + h + gap, y, h);
      put('lt', 12 + 2 * (h + gap), y, side, half); put('lb', 12 + 2 * (h + gap), y + half + 6, side, half);
      put('face', W - 12 - h, y, h); put('rs', W - 12 - 2 * h - gap, y, h);
      put('rt', W - 12 - 2 * (h + gap) - side, y, side, half); put('rb', W - 12 - 2 * (h + gap) - side, y + half + 6, side, half);
      const s = Math.min(46, half), mid = W / 2;
      const names = ['l3', 'view', 'gear', keys ? null : 'guide', 'menu', 'r3'].filter(Boolean), step = s + 10;
      // Two rows when the middle is too narrow for one.
      const room = W - 2 * (12 + 2 * (h + gap) + side + 14);
      const perRow = names.length * step <= room ? names.length : Math.ceil(names.length / 2);
      names.forEach((name, i) => {
        const row = Math.floor(i / perRow), count = Math.min(perRow, names.length - row * perRow);
        put(name, mid - count * step / 2 + 5 + (i % perRow) * step, perRow === names.length ? y + (h - s) / 2 : y + row * (half + 6) + (half - s) / 2, s);
      });
    } else {
      const free = area.bottom - area.top;
      const short = Math.min(W, area.bottom);
      const u = kind === 'tall' ? Math.min(W / 12.4, free / 6.7, 80 * common.size)
        : Math.min(clamp(short / 11.5, 36, 62) * common.size, W / 12.4, (area.bottom - 8) / 6.4);
      const m = Math.max(10, u * 0.4), H = 6.3 * u;
      const y = kind === 'tall' ? area.top + Math.max(8, (free - H) / 2) : area.bottom - H - 6;
      const R = W - m;
      put('lt', m, y, 1.9 * u, 0.95 * u); put('lb', m + 2.05 * u, y, 1.9 * u, 0.95 * u);
      put('rt', R - 1.9 * u, y, 1.9 * u, 0.95 * u); put('rb', R - 3.95 * u, y, 1.9 * u, 0.95 * u);
      put('ls', m, y + 1.2 * u, 2.9 * u); put('face', R - 2.9 * u, y + 1.2 * u, 2.9 * u);
      put('dpad', m + 2.5 * u, y + 3.7 * u, 2.6 * u); put('rs', R - 5.1 * u, y + 3.7 * u, 2.6 * u);
      put('l3', m + 0.3 * u, y + 5.1 * u, 0.95 * u); put('r3', R - 1.25 * u, y + 5.1 * u, 0.95 * u);
      const s = 0.85 * u, names = ['view', keys ? null : 'guide', 'menu'].filter(Boolean), step = s + 0.3 * u;
      const cy = kind === 'tall' ? y + 0.05 * u : area.bottom - s - 8;
      names.forEach((name, i) => put(name, W / 2 - names.length * step / 2 + 0.15 * u + i * step, cy, s));
      put('gear', W / 2 - s / 2, kind === 'tall' ? cy + s + 0.4 * u : cy - s - 0.3 * u, s);
    }
    root.className = `${kind} ${keys ? 'keys' : 'pad'}`;
    root.style.setProperty('--alpha', common.alpha);
    root.style.setProperty('--floor', `${area.top}px`);
    at.look = at.rs;
    for (const [name, el] of [...Object.entries(parts), ['look', lookPad]]) {
      const box = at[name];
      el.hidden = !box || (name === 'rs' && keys) || (name === 'look' && !keys);
      if (el.hidden) continue;
      el.style.cssText += `;left:${box[0]}px;top:${box[1]}px;width:${box[2]}px;height:${box[3]}px;--s:${Math.min(box[2], box[3])}px`;
    }
    for (const el of root.querySelectorAll('[data-c]')) {
      const small = el.querySelector('small');
      if (small) small.textContent = keys ? labelOf(bindOf(el.dataset.c)) : '';
    }
  }

  // ---- Entering and leaving ---------------------------------------------

  function show(visible) {
    root.hidden = !visible;
    if (!visible && active()) letGo();
  }

  // One run of a program; starting it again counts anew.
  const run = () => `${front.id}:${front.run}`;
  // Windows' own surfaces are never what is being played.
  const SHELL = ['', 'explorer', 'searchhost', 'startmenuexperiencehost', 'shellexperiencehost', 'lockapp'];

  function enter(auto) {
    if (on) return;
    on = true;
    automatic = auto;
    useProfile(SHELL.includes(front.id) ? profileId || 'default' : front.id);
    dismissed.delete(run());
    host.send({ t: 'game', on: true });
    host.send({ t: 'plug' });
    document.body.classList.add('gaming');
    host.changed();
    const what = style() === 'pad' ? '게임 패드' : '키보드·마우스 패드';
    if (front.elevated && style() === 'keys') host.hint('관리자 권한으로 켜진 게임이라 Windows가 입력을 막아요');
    else host.hint(auto ? `${front.title.slice(0, 30)} · ${what}를 켰어요` : `${what}를 켰어요`);
    if (driver === false && !read('t2told-driver', false)) {
      localStorage.setItem('t2told-driver', 'true');
      setTimeout(() => host.hint('PC의 T2Remote 창에서 ‘게임 패드’를 설치하면 Xbox 패드로 인식돼요'), 3200);
    }
  }

  function leave(byUser) {
    if (!on) return;
    // Do not bring it back by itself while the same game keeps running.
    if (byUser && front.id) dismissed.add(run());
    on = false;
    stopEditing();
    letGo();
    host.send({ t: 'game', on: false });
    document.body.classList.remove('gaming');
    host.changed();
  }

  let leaving = 0;
  function meet(next) {
    const before = front;
    front = next;
    if (next.id === before.id && next.run === before.run && next.game === before.game) return;
    const own = read(`t2game:${next.id}`, {});
    const wanted = Boolean(next.id) && host.option('autogame') && (own.auto ?? next.game);
    clearTimeout(leaving);
    if (wanted && !on && !dismissed.has(run())) enter(true);
    else if (on && profileId !== next.id && (wanted || !automatic) && !SHELL.includes(next.id)) { letGo(); useProfile(next.id); host.changed(); }
    // Alt+Tab or a dialog in between: wait a little before putting it away.
    else if (!wanted && on && automatic) leaving = setTimeout(() => leave(false), 5000);
  }

  let buzz = 0, buzzEnd = 0;
  function rumble({ big, small }) {
    clearInterval(buzz);
    clearTimeout(buzzEnd);
    if (!navigator.vibrate || !common.vibrate) return;
    const strength = Math.max(big, small * 0.7) / 255;
    if (strength < 0.05 || !on) { navigator.vibrate(0); return; }
    // Browsers have no strength, only length: pulse shorter for weaker.
    const pulse = () => navigator.vibrate(Math.round(20 + 80 * strength));
    pulse();
    buzz = setInterval(pulse, 100);
    buzzEnd = setTimeout(() => clearInterval(buzz), 5000);
  }

  // ---- Menu -------------------------------------------------------------

  function showMenu() {
    const keys = style() === 'keys';
    for (const b of menu.querySelectorAll('[data-style]')) b.classList.toggle('on', b.dataset.style === style());
    for (const b of menu.querySelectorAll('[data-preset]')) b.classList.toggle('on', b.dataset.preset === profile.preset);
    for (const el of menu.querySelectorAll('.only-keys')) el.hidden = !keys;
    $('pad-driver').hidden = driver !== false;
    $('pad-size').value = common.size;
    $('pad-alpha').value = common.alpha;
    $('pad-speed').value = profile.speed;
    $('pad-over').checked = common.over;
    $('pad-vibrate').checked = common.vibrate;
    $('pad-vibrate').parentElement.hidden = !navigator.vibrate;
    $('pad-auto').checked = profile.auto ?? front.game;
    $('pad-auto').parentElement.hidden = !profileId || profileId === 'default';
  }

  const redraw = () => { if (placed && on) place(placed); showMenu(); };

  menu.addEventListener('click', e => {
    const b = e.target.closest('button');
    if (!b) return;
    if (b.dataset.style) {
      if (b.dataset.style === 'pad' && !driver) { host.send({ t: 'plug' }); host.hint('먼저 PC의 T2Remote 창에서 ‘게임 패드’를 설치해 주세요'); return; }
      letGo();
      profile.style = b.dataset.style;
      saveProfile(); redraw(); transmit();
    } else if (b.dataset.preset) {
      letGo();
      profile.preset = b.dataset.preset;
      profile.binds = {};
      saveProfile(); redraw();
    }
  });
  menu.addEventListener('input', () => {
    common.size = Number($('pad-size').value);
    common.alpha = Number($('pad-alpha').value);
    profile.speed = Number($('pad-speed').value);
    common.over = $('pad-over').checked;
    common.vibrate = $('pad-vibrate').checked;
    if ($('pad-auto').checked !== (profile.auto ?? front.game)) profile.auto = $('pad-auto').checked;
    saveCommon(); saveProfile();
    if (placed && on) place(placed);
  });
  $('pad-exit').addEventListener('click', () => { host.closeMenus(); leave(true); });

  // ---- Choosing keys ----------------------------------------------------

  function stopEditing() {
    editing = '';
    document.body.classList.remove('editing');
    picker.hidden = true;
    $('pad-done').hidden = true;
  }
  $('pad-edit').addEventListener('click', () => {
    host.closeMenus();
    letGo();
    editing = '*';
    document.body.classList.add('editing');
    $('pad-done').hidden = false;
  });
  $('pad-done').addEventListener('click', stopEditing);
  function chooseKey(e) {
    const inside = [...root.querySelectorAll('[data-c]')].filter(el => {
      const box = el.getBoundingClientRect();
      return !el.closest('[hidden]') && e.clientX >= box.left && e.clientX <= box.right && e.clientY >= box.top && e.clientY <= box.bottom;
    });
    let control = inside.at(-1)?.dataset.c;
    if (!control) return;
    // The stick has four keys: the side that was touched.
    if (control === 'ls') {
      const box = parts.ls.getBoundingClientRect();
      const x = e.clientX - box.left - box.width / 2, y = e.clientY - box.top - box.height / 2;
      control = Math.abs(x) > Math.abs(y) ? (x > 0 ? 'sr' : 'sl') : (y > 0 ? 'sd' : 'su');
    }
    if (!(control in PRESETS.wasd)) return;
    editing = control;
    const names = { su: '스틱 위', sd: '스틱 아래', sl: '스틱 왼쪽', sr: '스틱 오른쪽', up: '십자 위', down: '십자 아래', left: '십자 왼쪽', right: '십자 오른쪽' };
    $('key-title').textContent = `${names[control] || control.toUpperCase()} 버튼에 넣을 키`;
    for (const b of picker.querySelectorAll('[data-bind]')) b.classList.toggle('on', b.dataset.bind === bindOf(control));
    picker.hidden = false;
  }
  for (const row of [['m1', 'm2', 'm3', 'wu', 'wd'], ['esc', ...Array.from({ length: 12 }, (_, i) => `f${i + 1}`)], ['grave', ...'1234567890', 'back'],
    ['tab', ...'qwertyuiop'], ['caps', ...'asdfghjkl', 'enter'], ['shift', ...'zxcvbnm', 'up'], ['ctrl', 'alt', 'space', 'left', 'down', 'right']]) {
    const line = document.createElement('div');
    for (const bind of row) {
      const b = document.createElement('button');
      b.dataset.bind = bind;
      b.textContent = labelOf(bind);
      line.append(b);
    }
    $('key-rows').append(line);
  }
  $('key-rows').addEventListener('click', e => {
    const bind = e.target.closest('button')?.dataset.bind;
    if (!bind) return;
    profile.binds[editing] = bind;
    saveProfile();
    picker.hidden = true;
    editing = '*';
    redraw();
  });
  $('key-cancel').addEventListener('click', () => { picker.hidden = true; editing = '*'; });

  addEventListener('blur', () => { if (on) letGo(); });

  return {
    // `host`: what the live view offers (send, hint, changed, menus, option).
    init(view) { host = view; },
    get on() { return on; },
    // The game hides the mouse pointer: touches on the picture turn the camera.
    looking: () => on && !front.cursor,
    look, place, show,
    toggle() { if (on) leave(true); else enter(false); },
    connect(padChannel) {
      channel = padChannel;
      channel.binaryType = 'arraybuffer';
      sequence = [0, 0];
    },
    ready() {
      host.send({ t: 'watch' });
      // Many games look for a controller only while they start.
      if (host.option('autogame') || on) host.send({ t: 'plug' });
      if (on) host.send({ t: 'game', on: true });
    },
    receive(m) {
      if (m.t === 'front') meet(m);
      else if (m.t === 'pad') { const had = style(); driver = m.ok; if (on && had !== style()) { redraw(); host.hint(style() === 'pad' ? 'Xbox 패드로 연결했어요' : '키보드·마우스로 바꿨어요'); } }
      else if (m.t === 'rumble') rumble(m);
    },
    // The connection is gone. The layout stays, so it is back with the picture.
    pause() {
      // The next answer is judged afresh, also when it is the same program.
      front = { ...front, id: '', game: false };
      clearTimeout(leaving);
      fingers.clear(); linger.clear();
      for (const s of Object.values(sticks)) s.x = s.y = 0;
      refresh();
      clearInterval(timer); clearInterval(buzz); timer = 0;
      channel = null;
      root.hidden = true;
      stopEditing();
    },
  };
})();
