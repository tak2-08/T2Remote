'use strict';
(() => {
  const $ = id => document.getElementById(id);
  const stage = $('stage'), video = $('screen'), home = $('home');
  const message = $('message'), pinBox = $('pin'), code = $('code'), retry = $('retry');
  const loader = $('loader'), mark = $('mark');
  const slots = [...pinBox.querySelectorAll('span')];

  let ws = null, pc = null, channel = null, timer = 0, stopped = false, live = false;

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
    if (ws) { ws.onclose = ws.onmessage = null; ws.close(); ws = null; }
    if (pc) { pc.onconnectionstatechange = pc.ontrack = null; pc.close(); pc = null; }
    channel = null;
    video.srcObject = null;
  }

  function lost(text) {
    close();
    if (stopped) return;
    show(text, { button: true });
    timer = setTimeout(connect, 2500);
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
        askPin(m.t === 'wrong' ? 'PIN이 달라요' : '시도가 너무 많아요. 1분 뒤 새 PIN을 입력하세요');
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
    channel = peer.createDataChannel('input', { ordered: true });
    Touch.connect(channel);
    peer.ontrack = event => {
      // Ask for the smallest buffer the browser allows.
      if ('jitterBufferTarget' in event.receiver) event.receiver.jitterBufferTarget = 0;
      video.srcObject = new MediaStream([event.track]);
      // iOS does not start a hidden video: render it behind the home screen.
      stage.hidden = false;
      video.play().catch(() => {});
    };
    peer.onconnectionstatechange = () => {
      if (peer.connectionState === 'failed' || peer.connectionState === 'disconnected') {
        lost('연결이 끊겼어요. 다시 시도합니다.');
      }
    };
    await peer.setLocalDescription(await peer.createOffer());
    await new Promise(resolve => {
      const done = () => peer.iceGatheringState === 'complete' && resolve();
      peer.addEventListener('icegatheringstatechange', done);
      setTimeout(resolve, 1000);
      done();
    });
    if (pc === peer) send({ t: 'offer', sdp: peer.localDescription.sdp });
  }

  video.addEventListener('playing', () => {
    if (live) return;
    live = true;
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
    show('연결을 끊었어요', { button: true });
  });
  retry.addEventListener('click', connect);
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
