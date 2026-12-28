'use strict';
// SHA-256 and HMAC-SHA-256. The browser's own crypto.subtle is only available
// on HTTPS pages, and T2Remote also runs over plain HTTP on the local network.
window.T2Hash = (() => {
  const primes = [];
  for (let n = 2; primes.length < 64; n++) {
    if (primes.every(p => n % p)) primes.push(n);
  }
  // Round constants: the fractional bits of the roots of the first primes.
  const bits = x => ((x % 1) * 2 ** 32) >>> 0;
  const K = primes.map(p => bits(Math.cbrt(p)));
  const H0 = primes.slice(0, 8).map(p => bits(Math.sqrt(p)));
  const rotr = (x, n) => (x >>> n) | (x << (32 - n));

  function digest(bytes) {
    const length = ((bytes.length + 8) >> 6) + 1 << 6;
    const data = new Uint8Array(length);
    data.set(bytes);
    data[bytes.length] = 0x80;
    const view = new DataView(data.buffer);
    view.setUint32(length - 4, bytes.length * 8);
    const h = H0.slice(), w = new Uint32Array(64);
    for (let block = 0; block < length; block += 64) {
      for (let i = 0; i < 64; i++) {
        if (i < 16) w[i] = view.getUint32(block + i * 4);
        else {
          const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
          const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
          w[i] = w[i - 16] + s0 + w[i - 7] + s1;
        }
      }
      let [a, b, c, d, e, f, g, k] = h;
      for (let i = 0; i < 64; i++) {
        const t1 = (k + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + K[i] + w[i]) >>> 0;
        const t2 = ((rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) + ((a & b) ^ (a & c) ^ (b & c))) >>> 0;
        k = g; g = f; f = e; e = (d + t1) >>> 0;
        d = c; c = b; b = a; a = (t1 + t2) >>> 0;
      }
      [a, b, c, d, e, f, g, k].forEach((v, i) => { h[i] = (h[i] + v) >>> 0; });
    }
    const out = new Uint8Array(32);
    const result = new DataView(out.buffer);
    h.forEach((v, i) => result.setUint32(i * 4, v));
    return out;
  }

  const encode = text => new TextEncoder().encode(text);
  const hex = bytes => [...bytes].map(b => b.toString(16).padStart(2, '0')).join('');

  function hmac(key, message) {
    let k = encode(key);
    if (k.length > 64) k = digest(k);
    const inner = new Uint8Array(64).fill(0x36), outer = new Uint8Array(64).fill(0x5c);
    k.forEach((b, i) => { inner[i] ^= b; outer[i] ^= b; });
    const join = (a, b) => { const r = new Uint8Array(a.length + b.length); r.set(a); r.set(b, a.length); return r; };
    return hex(digest(join(outer, digest(join(inner, encode(message))))));
  }

  return { sha256: text => hex(digest(encode(text))), hmac };
})();
