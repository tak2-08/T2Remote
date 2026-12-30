'use strict';
(() => {
  const $ = id => document.getElementById(id);
  const stage = $('stage'), video = $('screen'), home = $('home');
  const message = $('message'), pinBox = $('pin'), code = $('code'), retry = $('retry');
  const loader = $('loader'), mark = $('mark');
  const slots = [...pinBox.querySelectorAll('span')];

  let ws = null, pc = null, channel = null, timer = 0, stopped = false, live = false;
  // How often in a row connecting failed, and the grace given to a weak link.
  let attempts = 0, weak = 0;

  const token = {
    get: () => localStorage.getItem('t2token'),
    set: v => localStorage.setItem('t2token', v),
    clear: () => localStorage.removeItem('t2token'),
  };

  function show(text, { pin = false, button = false } = {}) {
    live = false;
    stage.hidden = true;
    Touch.hide();
    home.hidden = false;
    message.textContent = text;
    pinBox.hidden = !pin;
    retry.hidden = !button;
    loader.hidden = pin || button;
    home.classList.toggle('typing', pin);
  }

  function close() {
    clearTimeout(timer);
    clearTimeout(weak);
    clearInterval(meter);
    $('weak').hidden = $('perf').hidden = true;
    if (ws) { ws.onclose = ws.onmessage = null; ws.close(); ws = null; }
    if (pc) { pc.onconnectionstatechange = pc.ontrack = null; pc.close(); pc = null; }
    channel = null;
    // Start the next stream muted, or the browser would refuse to play it.
    Share.mute();
    video.srcObject = null;
  }

  function lost(text) {
    close();
    if (stopped) return;
    show(text, { button: true });
    // The first try follows at once: most breaks are short.
    timer = setTimeout(connect, [300, 1000, 2000][attempts++] ?? 3000);
  }

  function connect() {
    close();
    stopped = false;
    show('PC에 연결하는 중');
    ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`);
    ws.onclose = () => lost('PC에 연결할 수 없어요. 다시 시도합니다.');
    ws.onmessage = async event => {
      const m = JSON.parse(event.data);
      if (m.t === 'hello') {
        // Prove we hold the key without sending it (the link may be plain HTTP).
        if (token.get()) send({ t: 'auth', proof: T2Hash.hmac(T2Hash.sha256(token.get()), m.nonce) });
        else askPin('PC에 표시된 PIN 6자리를 입력하세요');
      } else if (m.t === 'ready') {
        if (m.token) token.set(m.token);
        code.blur();
        show('화면을 가져오는 중');
        await offer();
      } else if (m.t === 'unpaired') {
        token.clear();
        askPin('다시 페어링이 필요해요. PIN을 입력하세요');
      } else if (m.t === 'wrong' || m.t === 'locked') {
        const wait = m.seconds >= 120 ? `약 ${Math.ceil(m.seconds / 60)}분` : '1분';
        askPin(m.t === 'wrong' ? 'PIN이 달라요' : `시도가 너무 많아요. ${wait} 뒤 새 PIN을 입력하세요`);
        pinBox.classList.remove('shake'); void pinBox.offsetWidth; pinBox.classList.add('shake');
      } else if (m.t === 'answer' && pc) {
        await pc.setRemoteDescription({ type: 'answer', sdp: m.sdp });
      } else if (m.t === 'replaced') {
        stopped = true;
        close();
        show('PC에서 연결을 끊었거나 다른 기기가 접속했어요', { button: true });
      } else if (m.t === 'error') {
        lost('PC에서 화면을 시작하지 못했어요');
      }
    };
  }

  function send(value) { if (ws && ws.readyState === 1) ws.send(JSON.stringify(value)); }

  function askPin(text) {
    show(text, { pin: true });
    code.value = '';
    fill();
    code.focus();
  }

  function fill() {
    slots.forEach((slot, i) => {
      slot.textContent = code.value[i] || '';
      slot.classList.toggle('on', i < code.value.length);
    });
  }

  code.addEventListener('input', () => {
    code.value = code.value.replace(/\D/g, '').slice(0, 6);
    fill();
    if (code.value.length === 6) send({ t: 'pair', pin: code.value });
  });

  async function offer() {
    const peer = pc = new RTCPeerConnection();
    peer.addTransceiver('video', { direction: 'recvonly' });
    peer.addTransceiver('audio', { direction: 'recvonly' });
    channel = peer.createDataChannel('input', { ordered: true });
    // The controller's state: only the newest counts, so nothing is resent.
    Game.connect(peer.createDataChannel('pad', { ordered: false, maxRetransmits: 0 }));
    Touch.connect(channel);
    Share.connect(channel);
    channel.addEventListener('message', e => { if (e.data.includes('"t":"host"')) hostSide = JSON.parse(e.data); });
    const media = new MediaStream();
    peer.ontrack = event => {
      // Ask for the smallest buffer the browser allows.
      if ('jitterBufferTarget' in event.receiver) event.receiver.jitterBufferTarget = event.track.kind === 'video' ? 0 : 20;
      media.addTrack(event.track);
      if (video.srcObject !== media) video.srcObject = media;
      // iOS does not start a hidden video: render it behind the home screen.
      stage.hidden = false;
      video.play().catch(() => {});
    };
    peer.onconnectionstatechange = () => {
      const state = peer.connectionState;
      clearTimeout(weak);
      $('weak').hidden = state !== 'disconnected' || !live;
      if (state === 'failed') lost('연결이 끊겼어요. 다시 시도합니다.');
      // Wi-Fi often comes back by itself within a moment; then the picture just goes on.
      else if (state === 'disconnected') weak = setTimeout(() => lost('연결이 끊겼어요. 다시 시도합니다.'), live ? 4000 : 1500);
      else if (state === 'connected') watch(peer);
    };
    const description = await peer.createOffer();
    // Without this the browser plays the PC's sound in mono.
    const opus = description.sdp.match(/a=rtpmap:(\d+) opus\/48000\/2/)?.[1];
    const sdp = opus ? description.sdp.replace(`a=fmtp:${opus} `, `a=fmtp:${opus} stereo=1;`) : description.sdp;
    await peer.setLocalDescription({ type: 'offer', sdp });
    await new Promise(resolve => {
      const done = () => peer.iceGatheringState === 'complete' && resolve();
      peer.addEventListener('icegatheringstatechange', done);
      setTimeout(resolve, 1000);
      done();
    });
    if (pc === peer) send({ t: 'offer', sdp: peer.localDescription.sdp });
  }

  // ---- Link quality ------------------------------------------------------

  // Once a second: tell the PC how the link is doing so it can choose the bit
  // rate, notice a frozen picture, and show the numbers if wanted.
  let meter = 0, hostSide = null;
  function watch(peer) {
    clearInterval(meter);
    let last = null, still = 0, heard = 0, missing = 0;
    meter = setInterval(async () => {
      let stats;
      try { stats = await peer.getStats(); } catch { return; }
      if (pc !== peer) return;
      let video = null, pair = null;
      stats.forEach(s => {
        if (s.type === 'inbound-rtp' && s.kind === 'video') video = s;
        if (s.type === 'candidate-pair' && s.nominated && s.responsesReceived) pair = s;
      });
      if (!video) return;
      const now = { trips: pair?.totalRoundTripTime || 0, answers: pair?.responsesReceived || 0, at: performance.now(), lost: video.packetsLost || 0, nack: video.nackCount || 0, got: video.packetsReceived || 0,
        frames: video.framesDecoded || 0, bytes: video.bytesReceived || 0,
        wait: video.jitterBufferDelay || 0, out: video.jitterBufferEmittedCount || 0, work: video.totalDecodeTime || 0 };
      const before = last;
      last = now;
      if (!before) return;
      const seconds = (now.at - before.at) / 1000, got = now.got - before.got, frames = now.frames - before.frames;
      // A resent packet was lost once, too.
      const gone = Math.max(0, now.lost - before.lost, now.nack - before.nack);
      const lostShare = got + gone > 0 ? gone / (got + gone) : 0;
      // Only what was measured since the last report: one slow answer counts once.
      const answers = now.answers - before.answers;
      const measured = answers > 0 ? (now.trips - before.trips) / answers * 1000 : null;
      const trip = (pair?.currentRoundTripTime || 0) * 1000;
      // A still picture is a few packets a second: too few to judge by.
      heard += got; missing += gone;
      const enough = heard + missing >= 60;
      Touch.send({ t: 'net', lost: enough ? missing / (heard + missing) : 0, trip: measured });
      if (enough) heard = missing = 0;

      // The PC sends pictures even when nothing moves, so silence is a fault.
      still = frames > 0 || !live ? 0 : still + seconds;
      if (still > 8) { lost('화면이 멈춰 다시 연결합니다'); return; }
      if (still > 1.5) Touch.send({ t: 'refresh' });

      const perf = $('perf');
      perf.hidden = !live || !Touch.option('perf');
      if (perf.hidden) return;
      const per = (a, b) => b > 0 ? a / b * 1000 : 0;
      const delay = (trip || 0) / 2 + per(now.wait - before.wait, now.out - before.out) + per(now.work - before.work, frames) + (hostSide?.delay || 0);
      perf.textContent = [`${Math.round(frames / seconds)}fps`, `약 ${Math.round(delay)}ms`,
        `${((now.bytes - before.bytes) * 8 / seconds / 1e6).toFixed(1)}Mbps`, lostShare >= 0.005 && `손실 ${(lostShare * 100).toFixed(1)}%`].filter(Boolean).join(' · ');
      perf.classList.toggle('bad', lostShare > 0.03 || delay > 80);
    }, 1000);
  }

  video.addEventListener('playing', () => {
    if (live) return;
    live = true;
    attempts = 0;
    FX.dissolve(mark.getBoundingClientRect());
    home.hidden = true;
    keepAwake();
    stage.hidden = false;
    Touch.show();
  });
  document.addEventListener('gesturestart', e => e.preventDefault());

  $('disconnect').addEventListener('click', () => {
    stopped = true;
    close();
    Share.close();
    show('연결을 끊었어요', { button: true });
  });
  retry.addEventListener('click', () => { attempts = 0; connect(); });
  // The tablet found a network again: no need to wait for the next try.
  addEventListener('online', () => { if (!stopped && !live) connect(); });
  // A home-screen app has no reload button. Reload only if the PC answers,
  // otherwise iOS would leave an error page with no way back.
  $('reload').addEventListener('click', async () => {
    try {
      await fetch('/', { cache: 'no-store' });
      location.reload();
    } catch {
      connect();
    }
  });

  // Keep the tablet's screen on while showing the PC.
  let lock = null;
  async function keepAwake() {
    try {
      if (!lock || lock.released) lock = await navigator.wakeLock?.request('screen');
    } catch {}
  }

  // iOS suspends background pages; drop the stream and come back fresh.
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) close();
    else if (!stopped) connect();
  });

  connect();
})();
