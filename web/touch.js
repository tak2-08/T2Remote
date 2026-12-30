'use strict';
// The live view: laptop-style layout, gestures on the screen and the trackpad,
// zoom, keyboard, monitor choice and the status widget.
window.Touch = (() => {
  const $ = id => document.getElementById(id);
  const stage = $('stage'), view = $('view'), video = $('screen'), typing = $('typing');
  const bar = $('bar'), keys = $('keys'), handle = $('handle'), deck = $('deck'), pad = $('pad');
  const stats = $('stats'), monitorMenu = $('monitors'), extras = $('extras'), settings = $('settings');

  const LONG_PRESS = 450, SLOP = 10, DRAG_SLOP = 20, MAX_ZOOM = 6, BAR = 62;
  // Deleting into this filler is how Backspace is noticed in an "empty" field.
  const PAD_TEXT = '____________';

  const pref = {
    get: (key, fallback) => localStorage.getItem(`t2${key}`) ?? fallback,
    set: (key, value) => localStorage.setItem(`t2${key}`, value),
  };

  // `open`: the floating menu is showing right now.
  let channel = null, live = false, open = false;
  let layout = pref.get('layout', 'laptop');
  let trackpad = pref.get('mode', 'touch') === 'trackpad';
  let split = Number(pref.get('split', '0')) || 0;
  // Widgets and the key row are all opt-in; key groups start complete.
  const DEFAULTS = { clip: true, autogame: true, perf: false, menubar: false, stats: false, clock: false, media: false, shortcuts: false, keyrow: false,
    'keys-mod': true, 'keys-arrow': true, 'keys-edit': true, 'keys-nav': true };
  const option = name => pref.get(`opt-${name}`, DEFAULTS[name] ? '1' : '0') === '1';
  const WIDGETS = { stats: 'stats', clock: 'w-clock', media: 'w-media', shortcuts: 'w-shortcuts' };
  let extended = false, displays = null;
  let zoom = 1, tx = 0, ty = 0, focus = { x: 0.5, y: 0.5 };

  function send(message) {
    if (channel && channel.readyState === 'open') channel.send(JSON.stringify(message));
  }

  const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
  const keyboardOpen = () => document.activeElement === typing;
  const laptop = () => document.body.classList.contains('laptop');
  // Screen-as-trackpad only exists without a separate trackpad.
  const screenIsPad = () => Game.looking() || (trackpad && !laptop() && !extended);
  const barPinned = () => option('menubar') && !extended && !Game.on;

  // ---- Layout -----------------------------------------------------------

  // Heights of the status bar and home indicator, which CSS knows and JS needs.
  let insets = null;
  function safeArea() {
    if (!insets) {
      const probe = document.createElement('div');
      probe.style.cssText = 'position:fixed;visibility:hidden;padding:env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left)';
      document.body.append(probe);
      const style = getComputedStyle(probe);
      insets = { top: parseFloat(style.paddingTop) || 0, bottom: parseFloat(style.paddingBottom) || 0,
        left: parseFloat(style.paddingLeft) || 0, right: parseFloat(style.paddingRight) || 0 };
      probe.remove();
    }
    return insets;
  }

  // The menu button sits top right. Reserve a strip for it only if it would
  // otherwise cover the PC picture (and the close button of a PC window).
  function buttonStrip(screenH) {
    const aspect = (video.videoWidth || 16) / (video.videoHeight || 9);
    const beside = (innerWidth - Math.min(innerWidth, screenH * aspect)) / 2 >= 62;
    const above = (screenH - Math.min(screenH, innerWidth / aspect)) / 2 >= 28;
    return beside || above ? 0 : 30;
  }

  function relayout() {
    const vv = window.visualViewport;
    const height = vv ? Math.min(innerHeight, vv.height + vv.offsetTop) : innerHeight;
    const typingNow = keyboardOpen();
    keys.hidden = !live || !typingNow || !option('keyrow');
    const keysHeight = keys.hidden ? 0 : keys.offsetHeight || 48;
    const pinned = barPinned();
    document.body.classList.toggle('pinned', pinned);

    const safe = safeArea();
    let topH = live ? safe.top + (pinned ? BAR : 0) : 0;
    let screenH = height - topH - keysHeight - (typingNow ? 0 : safe.bottom);
    let isLaptop = false;
    const gaming = live && Game.on && !typingNow;
    if (gaming) {
      // The picture as large as it gets; the controller takes what is left.
      const natural = innerWidth * (video.videoHeight || 9) / (video.videoWidth || 16);
      screenH = Math.min(natural, height - topH);
      Game.place({ top: topH + screenH, bottom: height - Math.min(safe.bottom, 12), left: safe.left, right: innerWidth - safe.right });
    } else if (live && layout === 'laptop' && !extended && !typingNow && height >= 520) {
      // Too short for both (a phone held sideways): the picture gets it all.
      const room = height - topH;
      const natural = innerWidth * (video.videoHeight || 9) / (video.videoWidth || 16);
      // The screen takes the larger share; the rest becomes the trackpad.
      const wanted = split ? height * split - topH : clamp(natural, room * 0.42, room * 0.62);
      const top = Math.min(wanted, room - 170);
      if (top >= Math.min(natural, room * 0.4)) { screenH = top; isLaptop = true; }
    }
    Game.show(gaming);
    if (live && !pinned && !gaming) {
      const strip = buttonStrip(screenH);
      topH += strip;
      // In the laptop layout the trackpad gives up the space, not the screen.
      if (!isLaptop) screenH -= strip;
    }
    document.body.classList.toggle('laptop', isLaptop);
    const root = document.documentElement.style;
    root.setProperty('--top-h', `${Math.round(topH)}px`);
    root.setProperty('--screen-h', `${live ? Math.round(screenH) : height}px`);
    root.setProperty('--visible-h', `${Math.round(height - keysHeight)}px`);    deck.hidden = !isLaptop;
    $('grip').hidden = !isLaptop;
    updateBar();
    placeWidgets(isLaptop);
    $('kb').classList.toggle('on', typingNow);
    $('layout').classList.toggle('on', isLaptop);
    $('game-button').classList.toggle('on', Game.on);
    if (live) {
      if (typingNow) window.scrollTo(0, 0);
      if (typingNow && zoom > 1.02) centerOn(focus); else apply();
    }
  }

  function updateBar() {
    const pinned = barPinned();
    bar.hidden = !live || !(pinned || open);
    handle.hidden = !live || pinned;
    handle.classList.toggle('on', open);
  }
  // ---- View transform ---------------------------------------------------

  // Where the PC picture sits inside the untransformed view.
  function content() {
    const W = view.clientWidth || 1, H = view.clientHeight || 1;
    const vw = video.videoWidth || 16, vh = video.videoHeight || 9;
    const scale = Math.min(W / vw, H / vh);
    const w = vw * scale, h = vh * scale;
    return { x: (W - w) / 2, y: (H - h) / 2, w, h };
  }

  function apply() {
    const c = content(), W = stage.clientWidth, H = stage.clientHeight;
    tx = zoom * c.w <= W ? W / 2 - zoom * (c.x + c.w / 2) : clamp(tx, W - zoom * (c.x + c.w), -zoom * c.x);
    ty = zoom * c.h <= H ? H / 2 - zoom * (c.y + c.h / 2) : clamp(ty, H - zoom * (c.y + c.h), -zoom * c.y);
    view.style.transform = `translate(${tx}px, ${ty}px) scale(${zoom})`;
    $('fit').hidden = zoom < 1.02;
  }

  function centerOn(point) {
    const c = content();
    tx = stage.clientWidth / 2 - zoom * (c.x + point.x * c.w);
    ty = stage.clientHeight / 2 - zoom * (c.y + point.y * c.h);
    apply();
  }

  // Touch position -> fraction of the PC screen, or null outside the picture.
  function locate(x, y, anywhere) {
    const c = content(), box = stage.getBoundingClientRect();
    const fx = ((x - box.left - tx) / zoom - c.x) / c.w;
    const fy = ((y - box.top - ty) / zoom - c.y) / c.h;
    if (!anywhere && (fx < 0 || fx > 1 || fy < 0 || fy > 1)) return null;
    return { x: clamp(fx, 0, 1), y: clamp(fy, 0, 1) };
  }

  // Keep the PC cursor on screen while zoomed in and steering with a trackpad.
  function follow(point) {
    if (zoom < 1.02) return;
    const c = content(), W = stage.clientWidth, H = stage.clientHeight, m = 48;
    const x = tx + zoom * (c.x + point.x * c.w), y = ty + zoom * (c.y + point.y * c.h);
    if (x < m) tx += m - x; else if (x > W - m) tx -= x - (W - m);
    if (y < m) ty += m - y; else if (y > H - m) ty -= y - (H - m);
    apply();
  }

  // ---- Motion, sent once per frame --------------------------------------

  const pending = { wx: 0, wy: 0, at: null, rx: 0, ry: 0, move: null };
  let frame = 0, asked = 0;

  function flush() {
    cancelAnimationFrame(frame);
    frame = 0;
    const dx = Math.trunc(pending.wx), dy = Math.trunc(pending.wy);
    if (dx || dy) {
      pending.wx -= dx; pending.wy -= dy;
      send(pending.at ? { t: 'scroll', ...pending.at, dx, dy } : { t: 'wheel', dx, dy });
    }
    if (pending.rx || pending.ry) {
      send({ t: 'rel', dx: pending.rx, dy: pending.ry });
      pending.rx = pending.ry = 0;
      if (zoom > 1.02 && performance.now() - asked > 100) { asked = performance.now(); send({ t: 'cursor' }); }
    }
    if (pending.move) { send({ t: 'move', ...pending.move }); pending.move = null; }
  }
  const schedule = () => { if (!frame) frame = requestAnimationFrame(flush); };

  // Fingers moving down pull the page down, like on the tablet itself.
  // `at` is where to scroll; null means where the PC cursor already is.
  function scroll(dx, dy, at) {
    const k = (video.videoWidth || 1920) / (content().w * zoom || 1) * 1.1;
    pending.wx -= dx * k; pending.wy += dy * k; pending.at = at;
    schedule();
  }

  function steer(surface, dx, dy, ms) {
    if (Game.looking()) { Game.look(dx, dy); return; }
    const speed = Math.hypot(dx, dy) / Math.max(8, ms);
    const gain = 1.2 + Math.min(2.2, speed * 1.6);
    const across = clamp(surface.clientWidth, 360, 720);
    const aspect = (video.videoWidth || 16) / (video.videoHeight || 9);
    pending.rx += dx * gain / across;
    pending.ry += dy * gain / across * aspect;
    schedule();
  }

  // ---- Gestures ---------------------------------------------------------

  // The ring around the finger says what letting go or moving will do.
  const ring = $('ring');
  function showRing(state, x, y) {
    ring.hidden = !state;
    if (!state) return;
    if (x !== undefined) { ring.style.left = `${x}px`; ring.style.top = `${y}px`; }
    ring.className = state;
    ring.firstElementChild.textContent =
      state === 'held' ? '떼면 우클릭 · 끌면 드래그' : state === 'drag' ? '드래그 중' : '';
    ring.classList.toggle('below', ring.offsetTop < 100);
  }

  let probeId = 0, armedRight = false;
  const probes = new Map();
  // What the next touchend should do with the keyboard (mobile browsers only
  // open it from inside a touch handler).
  let after = null;

  function arm(on) {
    armedRight = on;
    $('right').classList.toggle('on', on);
    $('more').classList.toggle('on', on);
  }

  // `point` null means "where the PC cursor is".
  function click(point, right, x, y) {
    if (point) { send({ t: right ? 'right' : 'tap', ...point }); focus = point; }
    else send({ t: 'click', right });
    FX.ripple(x, y);
  }

  function surface(el, isPad) {
    const fingers = new Map();
    let one = null, two = null, lastTap = null;

    const cancelPress = () => { showRing(null); if (one) clearTimeout(one.timer); };
    const endDrag = () => { if (one && one.state === 'drag') { flush(); send({ t: 'up' }); } };
    const measure = () => {
      const [a, b] = [...fingers.values()];
      return { d: Math.hypot(a.x - b.x, a.y - b.y) || 1, x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
    };
    const reset = () => { cancelPress(); fingers.clear(); one = two = null; el.classList.remove('touching'); };

    el.addEventListener('pointerdown', e => {
      closeMenus();
      // A mouse or Magic Trackpad on the tablet: its right button.
      if (e.pointerType === 'mouse' && e.button === 2) {
        const point = isPad() ? null : locate(e.clientX, e.clientY);
        if (point || isPad()) click(point, true, e.clientX, e.clientY);
        return;
      }
      fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      try { el.setPointerCapture(e.pointerId); } catch {}
      el.classList.add('touching');
      if (fingers.size === 1) {
        const relative = isPad();
        const point = relative ? null : locate(e.clientX, e.clientY);
        // A touch right after a tap can turn into a drag, as on a laptop.
        const chain = relative && !Game.looking() && lastTap && e.timeStamp - lastTap.at < 300;
        const usable = relative || point !== null;
        const start = { x: e.clientX, y: e.clientY };
        one = { id: e.pointerId, start, last: start, point, relative, chain, moved: e.timeStamp, state: 'pending', probe: ++probeId };
        if (usable) send({ t: 'probe', id: one.probe, ...(point || {}) });
        one.timer = setTimeout(() => {
          if (one && one.state === 'pending' && usable && !Game.looking()) { one.state = 'held'; showRing('held'); }
        }, LONG_PRESS);
        if (usable && !chain && !Game.looking()) showRing('filling', e.clientX, e.clientY);
      } else if (fingers.size === 2) {
        cancelPress();
        endDrag();
        if (one) one.state = 'done';
        const p = measure();
        two = { ...p, start: p, zoom, anchor: isPad() ? null : locate(p.x, p.y, true), at: e.timeStamp, kind: null };
      }
    });

    el.addEventListener('pointermove', e => {
      const finger = fingers.get(e.pointerId);
      if (!finger) return;
      finger.x = e.clientX; finger.y = e.clientY;

      if (two && fingers.size >= 2) {
        const p = measure();
        if (!two.kind) {
          if (two.anchor && Math.abs(p.d - two.start.d) > 24) two.kind = 'zoom';
          else if (Math.hypot(p.x - two.start.x, p.y - two.start.y) > SLOP) two.kind = two.anchor && zoom > 1.02 ? 'zoom' : 'scroll';
        }
        if (two.kind === 'zoom') {
          zoom = clamp(two.zoom * p.d / two.start.d, 1, MAX_ZOOM);
          const c = content(), box = stage.getBoundingClientRect();
          tx = p.x - box.left - zoom * (c.x + two.anchor.x * c.w);
          ty = p.y - box.top - zoom * (c.y + two.anchor.y * c.h);
          apply();
        } else if (two.kind === 'scroll') {
          scroll(p.x - two.x, p.y - two.y, two.anchor ? locate(p.x, p.y, true) : null);
        }
        two.x = p.x; two.y = p.y;
        return;
      }

      if (!one || one.state === 'done' || e.pointerId !== one.id) return;
      const dx = e.clientX - one.last.x, dy = e.clientY - one.last.y;
      const moved = Math.hypot(e.clientX - one.start.x, e.clientY - one.start.y);
      if (one.state === 'pending' && moved > SLOP) {
        cancelPress();
        if (one.chain) { one.state = 'drag'; send({ t: 'press' }); }
        else one.state = one.relative ? 'move' : one.point ? 'scroll' : 'done';
      } else if (one.state === 'held' && moved > DRAG_SLOP) {
        // A held finger rolls a little as it lifts, hence the larger distance.
        one.state = 'drag';
        showRing('drag');
        send(one.relative ? { t: 'press' } : { t: 'down', ...one.point });
      }
      if (one.state === 'drag' && !ring.hidden) showRing('drag', e.clientX, e.clientY);
      if (one.state === 'scroll') scroll(dx, dy, one.point);
      else if (one.state === 'move' || (one.state === 'drag' && one.relative)) steer(el, dx, dy, e.timeStamp - one.moved);
      else if (one.state === 'drag') { pending.move = locate(e.clientX, e.clientY, true); schedule(); }
      if (one.state !== 'pending' && one.state !== 'held') { one.last = { x: e.clientX, y: e.clientY }; one.moved = e.timeStamp; }
    });

    function lift(e, cancelled) {
      if (!fingers.has(e.pointerId)) return;
      fingers.delete(e.pointerId);
      if (!fingers.size) el.classList.remove('touching');

      if (two) {
        // Two fingers tapped without moving: right click.
        if (!cancelled && !two.kind && e.timeStamp - two.at < 300) {
          const point = isPad() ? null : locate(two.start.x, two.start.y);
          if (point || isPad()) click(point, true, two.start.x, two.start.y);
          two.kind = 'used';
        }
        if (!fingers.size) { two = null; one = null; }
        return;
      }
      if (!one || e.pointerId !== one.id) return;
      cancelPress();
      if (one.state === 'drag') {
        flush();
        send({ t: 'up' });
      } else if (!cancelled && one.state === 'held') {
        click(one.point, true, e.clientX, e.clientY);
      } else if (!cancelled && one.state === 'pending') {
        tap(e);
      }
      one = null;
    }

    function tap(e) {
      if (!one.relative && !one.point) return;
      // Two quick taps land on the same pixel so Windows sees a double click.
      const again = lastTap && e.timeStamp - lastTap.at < 450 && Math.hypot(e.clientX - lastTap.x, e.clientY - lastTap.y) < 30;
      const point = again && !one.relative ? lastTap.point : one.point;
      lastTap = again ? null : { x: e.clientX, y: e.clientY, at: e.timeStamp, point };
      const right = armedRight;
      arm(false);
      click(point, right, e.clientX, e.clientY);
      after = right ? null : { probe: one.probe };
      // A mouse has no touchend, so decide right away.
      if (e.pointerType !== 'touch') settleKeyboard();
    }

    el.addEventListener('pointerup', e => lift(e, false));
    el.addEventListener('pointercancel', e => lift(e, true));
    el.addEventListener('contextmenu', e => e.preventDefault());
    // Stops mouse events being synthesised, which would close the keyboard.
    el.addEventListener('touchstart', e => e.preventDefault(), { passive: false });
    el.addEventListener('touchend', e => { e.preventDefault(); settleKeyboard(); }, { passive: false });
    return { reset };
  }

  const surfaces = [surface(stage, screenIsPad), surface(pad, () => true)];

  // The two buttons under the trackpad. The left one can be held while another
  // finger moves the cursor, to drag.
  for (const [id, right] of [['btn-left', false], ['btn-right', true]]) {
    const button = $(id);
    const release = cancelled => {
      if (!button.classList.contains('down')) return;
      button.classList.remove('down');
      if (!right) { flush(); send({ t: 'up' }); }
      else if (!cancelled) send({ t: 'click', right: true });
    };
    button.addEventListener('pointerdown', e => {
      try { button.setPointerCapture(e.pointerId); } catch {}
      button.classList.add('down');
      if (!right) send({ t: 'press' });
    });
    button.addEventListener('pointerup', () => release(false));
    button.addEventListener('pointercancel', () => release(true));
    button.addEventListener('touchstart', e => e.preventDefault(), { passive: false });
  }

  // ---- Keyboard ---------------------------------------------------------

  let sent = PAD_TEXT, autoOpened = false;
  const mods = new Set();

  function resetText() { typing.value = sent = PAD_TEXT; }

  function openKeyboard(auto) {
    autoOpened = auto;
    resetText();
    typing.focus({ preventScroll: true });
    typing.setSelectionRange(PAD_TEXT.length, PAD_TEXT.length);
    relayout();
  }

  function settleKeyboard() {
    if (!after) return;
    const text = probes.get(after.probe);
    after = null;
    if (text === true && !keyboardOpen()) openKeyboard(true);
    else if (text === false && keyboardOpen() && autoOpened) typing.blur();
  }

  function press(k, extra = {}) {
    send({ t: 'key', k, mods: [...mods], ...extra });
    clearMods();
  }

  function clearMods() {
    mods.clear();
    keys.querySelectorAll('[data-mod]').forEach(b => b.classList.remove('on'));
  }

  // Send only what changed. This covers Korean composition, autocorrect and
  // dictation, which all rewrite earlier characters.
  typing.addEventListener('input', () => {
    const before = [...sent], now = [...typing.value];
    let same = 0;
    while (same < before.length && same < now.length && before[same] === now[same]) same++;
    const removed = before.length - same;
    const added = now.slice(same).join('');
    if (mods.size && !removed && added.length === 1 && /[!-~ ]/.test(added)) {
      press(added === ' ' ? 'space' : added);
      resetText();
      return;
    }
    if (removed) send({ t: 'key', k: 'backspace', n: removed });
    if (added) send({ t: 'text', s: added });
    sent = typing.value;
    if (added.includes('\n') || now.length < 4 || (now.length > 300 && added.endsWith(' '))) resetText();
  });

  typing.addEventListener('focus', relayout);
  typing.addEventListener('blur', () => { autoOpened = false; clearMods(); relayout(); });

  keys.addEventListener('click', e => {
    const b = e.target.closest('button');
    if (!b) return;
    const { k, mod, combo } = b.dataset;
    if (mod) {
      if (mods.has(mod)) mods.delete(mod); else mods.add(mod);
      b.classList.toggle('on', mods.has(mod));
    } else {
      if (combo) send({ t: 'key', k: combo, mods: ['ctrl'] });
      else press(k);
      resetText();
    }
  });

  // ---- Toolbar and menus ------------------------------------------------

  // Buttons must not take focus away from the text field.
  for (const el of [bar, keys, extras, monitorMenu, settings, $('game'), $('game-menu'), $('widgets-left'), $('widgets-right'), deck, $('toast')]) {
    el.addEventListener('mousedown', e => { if (!e.target.matches('input[type=range]')) e.preventDefault(); });
  }

  let hintTimer = 0;
  function hint(text) {
    const el = $('hint');
    el.textContent = text;
    el.hidden = false;
    clearTimeout(hintTimer);
    hintTimer = setTimeout(() => { el.hidden = true; }, 2600);
  }

  // `keepBar`: a sub-menu is about to open from the bar.
  function closeMenus(keepBar) {
    extras.hidden = monitorMenu.hidden = settings.hidden = $('game-menu').hidden = true;
    if (!keepBar) { open = false; updateBar(); }
  }

  function toggleMenu(menu) {
    const show = menu.hidden;
    closeMenus(true);
    menu.hidden = !show;
  }

  handle.addEventListener('click', () => {
    if (open) closeMenus();
    else { open = true; updateBar(); }
  });
  handle.addEventListener('mousedown', e => e.preventDefault());
  $('game-button').addEventListener('click', () => { closeMenus(); Game.toggle(); });
  $('kb').addEventListener('click', () => { closeMenus(); if (keyboardOpen()) typing.blur(); else openKeyboard(false); });

  $('layout').addEventListener('click', () => {
    closeMenus();
    if (Game.on) {
      layout = 'laptop';
      pref.set('layout', layout);
      Game.toggle();
      return;
    }
    if (extended) { hint('서브 모니터는 전체 화면으로 씁니다'); return; }
    layout = laptop() ? 'full' : 'laptop';
    pref.set('layout', layout);
    zoom = 1;
    relayout();
    if (layout === 'laptop' && !laptop()) hint('이 화면 크기에서는 트랙패드 자리가 없어요');
  });

  $('monitor').addEventListener('click', () => {
    send({ t: 'displays' });
    buildMonitorMenu();
    toggleMenu(monitorMenu);
  });

  function item(label, note, on, action) {
    const b = document.createElement('button');
    b.textContent = label;
    if (note) { const s = document.createElement('small'); s.textContent = note; b.append(s); }
    b.classList.toggle('on', on);
    b.addEventListener('click', () => { closeMenus(); action(); });
    monitorMenu.append(b);
  }

  function buildMonitorMenu() {
    monitorMenu.replaceChildren();
    if (!displays) return;
    displays.list.forEach((d, i) => item(`모니터 ${i + 1}`, `${d.width} × ${d.height}${d.primary ? ' · 주 모니터' : ''}`,
      d.current && !displays.extended, () => choose(d.primary ? 'main' : d.id)));
    if (displays.virtual) {
      item('서브 모니터', '이 태블릿을 PC의 두 번째 화면으로', displays.extended, () => choose('extend'));
    } else {
      const p = document.createElement('p');
      p.textContent = '서브 모니터로 쓰려면 PC의 T2Remote 창에서 ‘서브 모니터 설치’를 눌러 주세요.';
      monitorMenu.append(p);
    }
  }

  // The second screen is sized to this tablet, sharper than 1x but readable.
  function screenSize() {
    const k = Math.min(devicePixelRatio || 1, 1.5);
    return { w: Math.round(innerWidth * k), h: Math.round(innerHeight * k) };
  }

  function choose(id) {
    pref.set('display', id);
    if (id === 'extend') {
      hint('서브 모니터를 여는 중');
      send({ t: 'display', id, ...screenSize() });
    } else send({ t: 'display', id });
  }

  // ---- Widgets and settings ---------------------------------------------

  $('settings-button').addEventListener('click', () => toggleMenu(settings));

  const floating = document.createElement('div');
  floating.className = 'floating';
  document.body.append(floating);

  // Beside the trackpad when there is room, otherwise a card over the picture.
  // Elements are only moved when their place changes, so animations don't replay.
  function placeWidgets(isLaptop) {
    const narrow = (innerWidth - clamp(innerWidth * 0.334, 320, innerWidth)) / 2 < 180;
    document.body.classList.toggle('narrow', narrow);
    const beside = isLaptop && !narrow;
    for (const [name, id] of Object.entries(WIDGETS)) {
      const el = $(id);
      const parent = beside ? $(name === 'stats' ? 'side-left' : 'side-right') : floating;
      if (el.parentElement !== parent) parent.append(el);
      el.hidden = !live || !option(name);
    }
    floating.hidden = beside || Game.on || !live || keyboardOpen() || !Object.keys(WIDGETS).some(option);
    watchStats();
    tick();
  }

  let watching = false;
  function watchStats() {
    const want = live && option('stats');
    if (want !== watching) { watching = want; send({ t: 'stats', on: want }); }
  }

  let clockTimer = 0;
  function tick() {
    clearTimeout(clockTimer);
    if (!live || !option('clock')) return;
    const now = new Date();
    $('clock-time').textContent = now.toLocaleTimeString('ko-KR', { hour: '2-digit', minute: '2-digit', hour12: false });
    $('clock-date').textContent = now.toLocaleDateString('ko-KR', { month: 'long', day: 'numeric', weekday: 'long' });
    clockTimer = setTimeout(tick, 1000);
  }

  for (const el of [$('w-media'), $('w-shortcuts')]) {
    el.addEventListener('click', e => {
      const b = e.target.closest('button');
      if (b) send({ t: 'key', k: b.dataset.k, mods: b.dataset.mods ? b.dataset.mods.split(' ') : [] });
    });
  }

  function showOptions() {
    for (const input of settings.querySelectorAll('input')) input.checked = option(input.dataset.setting);
    $('key-groups').hidden = !option('keyrow');
    for (const key of keys.querySelectorAll('button')) key.hidden = !option(`keys-${key.dataset.group}`);
  }
  settings.addEventListener('change', e => {
    pref.set(`opt-${e.target.dataset.setting}`, e.target.checked ? '1' : '0');
    clearMods();
    showOptions();
    relayout();
  });
  showOptions();
  function gauge(id, percent, value, detail) {
    const g = $(id);
    g.querySelector('i').style.setProperty('--p', Math.round(percent || 0));
    g.querySelector('em').textContent = value;
    g.querySelector('small').textContent = detail;
  }

  const gib = bytes => bytes / 1024 ** 3;
  const ghz = mhz => mhz ? `${(mhz / 1000).toFixed(1)}GHz` : '';
  const join = parts => parts.filter(Boolean).join(' · ') || '–';

  function showStats({ cpu, gpu, ram }) {
    gauge('g-cpu', cpu.usage, cpu.usage == null ? '–' : `${cpu.usage}%`,
      join([ghz(cpu.mhz)]));
    if (gpu) {
      gauge('g-gpu', gpu.usage, gpu.usage == null ? '–' : `${gpu.usage}%`,
        join([gpu.temp != null && `${gpu.temp}°`, ghz(gpu.mhz), gpu.watts != null && `${gpu.watts}W`]));
    } else gauge('g-gpu', 0, '–', 'NVIDIA만 지원');
    if (ram) gauge('g-ram', 100 * ram.used / ram.total, `${Math.round(100 * ram.used / ram.total)}%`,
      `${gib(ram.used).toFixed(1)} / ${Math.round(gib(ram.total))}GB`);
  }

  function showMode() {
    $('mode').textContent = `터치 방식: ${trackpad ? '트랙패드' : '직접 터치'}`;
    $('mode').hidden = laptop() || extended;
  }
  $('more').addEventListener('click', () => { showMode(); toggleMenu(extras); });
  $('mode').addEventListener('click', () => {
    trackpad = !trackpad;
    pref.set('mode', trackpad ? 'trackpad' : 'touch');
    closeMenus();
    hint(trackpad ? '문질러 커서 이동 · 탭 클릭 · 두 번 탭 후 끌기 = 드래그' : '누른 곳이 클릭 · 길게 = 우클릭 · 끌기 = 스크롤');
  });
  $('right').addEventListener('click', () => {
    closeMenus();
    arm(!armedRight);
    if (armedRight) hint('우클릭할 곳을 누르세요');
  });
  $('fit').addEventListener('click', () => { closeMenus(); zoom = 1; apply(); });

  const root = document.documentElement;
  const fullscreen = root.requestFullscreen || root.webkitRequestFullscreen;
  $('full').hidden = !fullscreen || matchMedia('(display-mode: fullscreen)').matches;
  $('full').addEventListener('click', () => {
    closeMenus();
    const current = document.fullscreenElement || document.webkitFullscreenElement;
    if (current) (document.exitFullscreen || document.webkitExitFullscreen).call(document);
    else fullscreen.call(root);
  });

  // Drag the grip to share the height between screen and trackpad.
  const grip = $('grip');
  let gripping = false;
  grip.addEventListener('pointerdown', e => { gripping = true; try { grip.setPointerCapture(e.pointerId); } catch {} });
  grip.addEventListener('pointermove', e => {
    if (!gripping) return;
    split = clamp((e.clientY - 8) / innerHeight, 0.3, 0.8);
    relayout();
  });
  for (const type of ['pointerup', 'pointercancel']) {
    grip.addEventListener(type, () => { if (gripping) { gripping = false; pref.set('split', String(split)); } });
  }

  if (window.visualViewport) {
    visualViewport.addEventListener('resize', relayout);
    visualViewport.addEventListener('scroll', relayout);
  }
  addEventListener('resize', () => { insets = null; relayout(); });
  video.addEventListener('resize', relayout);

  // ---- Messages from the PC ---------------------------------------------

  function receive(e) {
    const m = JSON.parse(e.data);
    if (m.t === 'probe') {
      probes.set(m.id, m.text);
      if (probes.size > 20) probes.delete(probes.keys().next().value);
    } else if (m.t === 'cursor') {
      follow(m);
    } else if (m.t === 'focus' && m.text && !keyboardOpen()) {
      // Too late to open it ourselves: draw attention to the button.
      const kb = bar.hidden ? handle : $('kb');
      kb.classList.remove('pulse'); void kb.offsetWidth; kb.classList.add('pulse');
    } else if (m.t === 'displays') {
      const was = extended;
      displays = m;
      extended = m.extended;
      if (was !== extended) {
        zoom = 1;
        open = false;
        relayout();
        if (extended) hint('서브 모니터로 연결했어요');
      }
      if (!monitorMenu.hidden) buildMonitorMenu();
    } else if (m.t === 'display' && !m.ok) {
      pref.set('display', 'main');
      hint('서브 모니터를 열지 못했어요');
    } else if (m.t === 'stats') {
      showStats(m);
    } else Game.receive(m);
  }

  Game.init({ send, hint, option, toggleMenu, closeMenus, changed: () => { zoom = 1; if (live) relayout(); } });

  return {
    send, option,
    connect(dataChannel) {
      channel = dataChannel;
      channel.addEventListener('message', receive);
      channel.addEventListener('open', () => {
        // Come back to the screen that was in use before.
        const last = pref.get('display', 'main');
        if (last !== 'main') choose(last);
        send({ t: 'displays' });
        watching = false;
        watchStats();
        Game.ready();
      });
    },
    show() {
      live = true;
      open = false;
      zoom = 1;
      relayout();
      // Say once where the menu went.
      if (!pref.get('seen-dot', '')) { pref.set('seen-dot', '1'); hint('오른쪽 위 점을 누르면 메뉴가 열려요'); }
    },
    hide() {
      live = false;
      Game.pause();
      extended = false;
      typing.blur();
      closeMenus();
      bar.hidden = handle.hidden = $('grip').hidden = true;
      surfaces.forEach(s => s.reset());
      arm(false);
      deck.hidden = bar.hidden = keys.hidden = handle.hidden = floating.hidden = true;
      clearTimeout(clockTimer);
      watching = false;
      $('hint').hidden = true;
      document.body.classList.remove('laptop');
    },
  };
})();
