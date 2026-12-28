// Small touches of motion: a ripple where the PC was clicked, and the logo
// crumbling into grains when the picture arrives.
window.FX = (() => {
  const canvas = document.getElementById('fx');
  const calm = matchMedia('(prefers-reduced-motion: reduce)').matches;

  function ripple(x, y) {
    if (calm) return;
    const el = document.createElement('div');
    el.className = 'ripple';
    el.style.left = `${x}px`;
    el.style.top = `${y}px`;
    document.body.append(el);
    el.addEventListener('animationend', () => el.remove());
  }

  // `box` is where the element was; call before hiding it.
  function dissolve(box) {
    if (calm || !canvas || !box.width) return;
    const ctx = canvas.getContext('2d');
    const dpr = Math.min(devicePixelRatio || 1, 2);
    canvas.width = innerWidth * dpr;
    canvas.height = innerHeight * dpr;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    const grains = Array.from({ length: 90 }, (_, i) => ({
      x: box.left + Math.random() * box.width,
      y: box.top + Math.random() * box.height,
      vx: (Math.random() - 0.5) * 120,
      vy: -40 - Math.random() * 90,
      size: 2 + Math.random() * 3,
      color: i % 3 ? '#ff6600' : '#e7e9ea',
    }));
    const start = performance.now();
    let last = start;
    (function frame(now) {
      const dt = Math.min(0.033, (now - last) / 1000);
      last = now;
      const age = (now - start) / 650;
      ctx.clearRect(0, 0, innerWidth, innerHeight);
      if (age >= 1) return;
      ctx.globalAlpha = 1 - age;
      for (const g of grains) {
        g.vy += 420 * dt;
        g.x += g.vx * dt;
        g.y += g.vy * dt;
        ctx.fillStyle = g.color;
        ctx.fillRect(g.x, g.y, g.size, g.size);
      }
      requestAnimationFrame(frame);
    })(start);
  }

  return { ripple, dissolve };
})();
