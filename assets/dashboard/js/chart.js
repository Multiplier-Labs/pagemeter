// SPDX-License-Identifier: MIT OR Apache-2.0
// The main chart: one metric over time with the comparison period overlaid.
// Drawn as SVG; keyboard users move a cursor with the arrow keys and hear
// each value (SPEC §9.1, §9.3). The "Table" toggle shows the same data as a
// table.

import { h, s, mount } from './dom.js';

/**
 * The y axis for values up to `max`: the smallest "nice" step (1, 2, 2.5 or
 * 5 times a power of ten) that covers `max` in at most five steps, drawn
 * with four or five steps. With `whole` set (counts, seconds) the step is a
 * whole number, so every label is too.
 */
export function yAxis(max, whole = false) {
  const top = max > 0 ? max : 1;
  let exp = 10 ** Math.floor(Math.log10(top / 5 || 1));
  if (whole) exp = Math.max(1, exp);
  for (;;) {
    for (const m of [1, 2, 2.5, 5]) {
      const step = m * exp;
      if (whole && !Number.isInteger(step)) continue;
      const steps = Math.ceil(top / step - 1e-9);
      if (steps <= 5) {
        const n = Math.max(4, steps);
        return { max: step * n, steps: n };
      }
    }
    exp *= 10;
  }
}

function linePath(values, x, y) {
  let d = '';
  let pen = false;
  values.forEach((v, i) => {
    if (v === null || v === undefined) { pen = false; return; }
    d += `${pen ? 'L' : 'M'}${x(i).toFixed(1)},${y(v).toFixed(1)}`;
    pen = true;
  });
  return d;
}

function areaPath(values, x, y, y0) {
  const segs = [];
  let cur = [];
  values.forEach((v, i) => {
    if (v === null || v === undefined) {
      if (cur.length) segs.push(cur);
      cur = [];
    } else cur.push(i);
  });
  if (cur.length) segs.push(cur);
  return segs.map((idx) => {
    const top = idx.map((i, k) => `${k ? 'L' : 'M'}${x(i).toFixed(1)},${y(values[i]).toFixed(1)}`).join('');
    return `${top}L${x(idx[idx.length - 1]).toFixed(1)},${y0}L${x(idx[0]).toFixed(1)},${y0}Z`;
  }).join('');
}

/**
 * Render into `container`:
 *   points: [{label, value, previous, previousLabel}]
 *   name: metric display name; format: value formatter;
 *   labelShort(label): x-axis label; labelLong(label): tooltip label;
 *   compare: draw the comparison line;
 *   whole: values are whole numbers, so y-axis labels should be too.
 * Returns {destroy}.
 */
export function renderChart(container, opts) {
  const { points, name, format, labelShort, labelLong, compare, whole } = opts;
  const wrap = h('div', { class: 'chart-wrap' });
  const live = h('div', { class: 'sr-only', 'aria-live': 'polite' });
  const tip = h('div', { class: 'tooltip', hidden: true });
  mount(container, wrap, live);
  let cursor = -1;
  let observer;

  const values = points.map((p) => p.value);
  const prev = points.map((p) => p.previous);
  const all = values.concat(compare ? prev : []).filter((v) => v !== null && v !== undefined);
  const { max, steps } = yAxis(Math.max(0, ...all), whole);
  const total = values.reduce((a, v) => a + (v || 0), 0);
  let peak = -1;
  values.forEach((v, i) => { if (v !== null && (peak < 0 || v > values[peak])) peak = i; });
  const summary = points.length
    ? `${name} chart, ${points.length} points from ${labelLong(points[0].label)} to ${labelLong(points[points.length - 1].label)}.`
      + (peak >= 0 ? ` Highest ${format(values[peak])} on ${labelLong(points[peak].label)}.` : '')
      + ' Use the arrow keys to read each value.'
    : `${name} chart: no data.`;

  function draw() {
    const W = Math.max(280, Math.floor(wrap.clientWidth || container.clientWidth || 800));
    const H = W < 500 ? 200 : 260;
    const padL = 44;
    const padR = 8;
    const padT = 10;
    const padB = 26;
    const n = points.length;
    const x = (i) => padL + (n <= 1 ? (W - padL - padR) / 2 : (i * (W - padL - padR)) / (n - 1));
    const y = (v) => padT + (H - padT - padB) * (1 - v / max);
    const y0 = H - padB;

    const svg = s('svg', {
      class: 'chart', viewBox: `0 0 ${W} ${H}`, width: W, height: H, tabindex: '0', role: 'img',
      'aria-label': summary, focusable: 'true',
    });
    // Grid and y labels.
    for (let k = 0; k <= steps; k++) {
      const v = (max * k) / steps;
      const yy = y(v);
      svg.append(s('line', { class: 'grid', x1: padL, x2: W - padR, y1: yy, y2: yy }));
      svg.append(s('text', { x: padL - 8, y: yy + 4, 'text-anchor': 'end', text: format(v) }));
    }
    // X labels: about one per 110 px.
    const every = Math.max(1, Math.ceil(n / Math.max(2, Math.floor((W - padL) / 110))));
    for (let i = 0; i < n; i += every) {
      svg.append(s('text', { x: x(i), y: H - 6, 'text-anchor': i === 0 ? 'start' : 'middle', text: labelShort(points[i].label) }));
    }
    svg.append(s('path', { class: 'area', d: areaPath(values, x, y, y0) }));
    if (compare) svg.append(s('path', { class: 'line previous', d: linePath(prev, x, y) }));
    svg.append(s('path', { class: 'line', d: linePath(values, x, y) }));
    // Approximate (imported) stretches: dotted over the line.
    points.forEach((p, i) => {
      if (!p.approximate || p.value === null || p.value === undefined) return;
      const a = Math.max(0, i - 0.5);
      const b = Math.min(n - 1, i + 0.5);
      const lerp = (t) => {
        const k = Math.floor(t);
        const f = t - k;
        const v0 = values[k];
        const v1 = values[Math.min(n - 1, k + 1)];
        if (v0 === null || v1 === null || v0 === undefined || v1 === undefined) return null;
        return v0 + (v1 - v0) * f;
      };
      const ya = lerp(a);
      const yb = lerp(b);
      if (ya === null || yb === null) return;
      svg.append(s('path', { class: 'line dotted-over', d: `M${x(a).toFixed(1)},${y(ya).toFixed(1)}L${x(i).toFixed(1)},${y(p.value).toFixed(1)}L${x(b).toFixed(1)},${y(yb).toFixed(1)}` }));
    });
    const cur = s('line', { class: 'cursor off', y1: padT, y2: y0, x1: 0, x2: 0 });
    const dot = s('circle', { class: 'point off', r: 3.5, cx: 0, cy: 0 });
    svg.append(cur, dot);

    const show = (i, announce) => {
      if (i < 0 || i >= n) return;
      cursor = i;
      const p = points[i];
      cur.setAttribute('x1', x(i));
      cur.setAttribute('x2', x(i));
      cur.classList.remove('off');
      if (p.value !== null && p.value !== undefined) {
        dot.setAttribute('cx', x(i));
        dot.setAttribute('cy', y(p.value));
        dot.classList.remove('off');
      } else dot.classList.add('off');
      const lines = [h('div', { text: labelLong(p.label) }), h('strong', { text: `${name}: ${format(p.value)}` })];
      if (compare && p.previousLabel) {
        lines.push(h('div', { class: 'muted', text: `${labelLong(p.previousLabel)}: ${format(p.previous)}` }));
      }
      mount(tip, lines);
      tip.hidden = false;
      const left = Math.min(Math.max(0, x(i) + 12), W - 180);
      tip.style.left = `${left}px`;
      tip.style.top = '4px';
      if (announce) {
        live.textContent = `${labelLong(p.label)}: ${format(p.value)}${compare && p.previousLabel ? `; ${labelLong(p.previousLabel)}: ${format(p.previous)}` : ''}`;
      }
    };
    const hide = () => {
      tip.hidden = true;
      cur.classList.add('off');
      dot.classList.add('off');
    };
    svg.addEventListener('mousemove', (e) => {
      const r = svg.getBoundingClientRect();
      const px = ((e.clientX - r.left) / r.width) * W;
      const i = n <= 1 ? 0 : Math.round(((px - padL) / (W - padL - padR)) * (n - 1));
      show(Math.max(0, Math.min(n - 1, i)), false);
    });
    svg.addEventListener('mouseleave', hide);
    svg.addEventListener('blur', hide);
    svg.addEventListener('keydown', (e) => {
      let i = cursor;
      if (e.key === 'ArrowRight') i = cursor < 0 ? 0 : Math.min(n - 1, cursor + 1);
      else if (e.key === 'ArrowLeft') i = cursor < 0 ? n - 1 : Math.max(0, cursor - 1);
      else if (e.key === 'Home') i = 0;
      else if (e.key === 'End') i = n - 1;
      else if (e.key === 'Escape') { hide(); return; }
      else return;
      e.preventDefault();
      show(i, true);
    });
    mount(wrap, svg, tip);
  }

  draw();
  if (window.ResizeObserver) {
    let lastW = wrap.clientWidth;
    observer = new ResizeObserver(() => {
      if (Math.abs(wrap.clientWidth - lastW) > 4) { lastW = wrap.clientWidth; draw(); }
    });
    observer.observe(wrap);
  }
  return { destroy() { if (observer) observer.disconnect(); } };
}

/** A tiny sparkline path for list rows (decorative). */
export function sparkline(values, w = 64, hgt = 18) {
  const max = Math.max(1, ...values);
  const n = values.length;
  const d = values.map((v, i) => `${i ? 'L' : 'M'}${n <= 1 ? 0 : ((i * w) / (n - 1)).toFixed(1)},${(hgt - 1 - ((hgt - 2) * v) / max).toFixed(1)}`).join('');
  return s('svg', { class: 'spark', viewBox: `0 0 ${w} ${hgt}`, 'aria-hidden': 'true', focusable: 'false' }, s('path', { d }));
}
