import { createStar } from './star.js';

const $ = (selector, root = document) => root.querySelector(selector);
const $$ = (selector, root = document) => [...root.querySelectorAll(selector)];
const clamp = (x, low = 0, high = 1) => Math.min(high, Math.max(low, x));
const mix = (a, b, t) => a + (b - a) * t;
const smooth = (t) => t * t * (3 - 2 * t);
const root = document.documentElement;
const reduced = matchMedia('(prefers-reduced-motion: reduce)');

/* Motion switch: one button stops everything that moves by itself. */
let paused = reduced.matches, flightsSeen = false;
const motionButton = $('[data-motion]');
const flights = $('[data-flights]');
function fly() { if (paused || !flightsSeen || document.hidden) flights.pauseAnimations(); else flights.unpauseAnimations(); }
new IntersectionObserver((entries) => { flightsSeen = entries.at(-1).isIntersecting; fly(); }).observe(flights);
function setPaused(value) {
  paused = value;
  root.toggleAttribute('data-paused', paused);
  const label = paused ? 'Play motion' : 'Pause motion';
  motionButton.setAttribute('aria-label', label);
  motionButton.title = label;
  $('use', motionButton).setAttribute('href', paused ? '#i-play' : '#i-pause');
  fly();
  wake();
}

/* The star travels: horizon behind the hero, full disc behind the window, sun of the agents. */
const sky = $('[data-sky]'), canvas = $('.sky-star'), heroCopy = $('[data-hero-copy]'), heroWindow = $('.hero .window');
const orbit = $('[data-orbit]');
let drawStar = null;
try { drawStar = createStar(canvas); } catch (error) { console.warn(error); }
root.classList.toggle('no-star', !drawStar);
canvas.addEventListener('webglcontextlost', () => { drawStar = null; root.classList.add('no-star'); root.classList.remove('live-star'); });

let place;
function measure() {
  // Layout position, whatever the entrance animation is doing to the element.
  const top = (el) => { let y = 0; for (; el; el = el.offsetParent) y += el.offsetTop; return y; };
  const width = canvas.clientWidth, height = canvas.clientHeight, wide = width >= 1000;
  drawnAt = -1;
  if (!width || !height) { place = null; return; }
  const box = orbit.getBoundingClientRect(), style = getComputedStyle(orbit);
  const read = (name) => parseFloat(style.getPropertyValue(name));
  const windowTop = top(heroWindow), windowWidth = heroWindow.offsetWidth, windowHeight = heroWindow.offsetHeight;
  const end = top(sky) + sky.offsetHeight - height, sunTop = top(orbit) + box.height / 2;
  place = {
    width, height, wide, end,
    bottom: end + height,
    horizon: { r: Math.max(width * .87, 620), top: windowTop - (wide ? 66 : 50) },
    disc: { r: Math.hypot(windowWidth, windowHeight) * .49, at: Math.max(1, windowTop + windowHeight / 2 - height / 2) },
    // The star waits where the orbit will come to rest, then sinks to meet it once the heading has passed.
    sun: { r: read('--star'), x: box.left + box.width / 2, top: sunTop, wait: sunTop - end, at: top($('.agents h2')) - height * .74, dock: Math.max(height * .7, sunTop - top($('.agents')) + 80) },
    rings: [1, 2].map((n) => [read(`--rx${n}`) / 100 * box.width, read(`--ry${n}`) / 100 * box.height]),
    tilt: read('--tilt') * Math.PI / 180,
  };
  root.classList.toggle('live-star', !!drawStar && wide && !reduced.matches);
}

function starFor(y) {
  const { width, height, horizon, disc, sun, wide } = place;
  if (reduced.matches) return { x: width / 2, y: horizon.top + horizon.r, r: horizon.r, gain: 1, docked: 1 };
  if (y <= disc.at) {
    const t = Math.max(y, 0) / disc.at;
    const r = Math.exp(mix(Math.log(horizon.r), Math.log(disc.r), t));
    return { x: width / 2, y: mix(horizon.top, height / 2 - disc.r, t) + r, r, gain: 1, docked: 0 };
  }
  // A phone has no room for the flight to the agents: the star sets there, and a still one waits below.
  if (!wide) {
    const t = clamp((y - disc.at) / (height * .5));
    return { x: width / 2, y: height / 2, r: disc.r * mix(1, .8, t), gain: 1 - smooth(t), docked: 1 };
  }
  const t = smooth(clamp((y - disc.at) / Math.max(sun.at - disc.at, height * .3)));
  const orbitY = sun.top - y, docked = smooth(clamp((sun.dock - orbitY) / (height * .2) + 1));
  return {
    x: mix(width / 2, sun.x, t),
    y: mix(mix(height / 2, sun.wait, t), orbitY, docked),
    r: Math.exp(mix(Math.log(disc.r), Math.log(sun.r), t)),
    gain: 1,
    docked,
  };
}

/* Agents in orbit. The active one holds the thread. */
const agentList = $('.orbit-list');
const agents = $$('li', agentList).map((item) => ({ item, button: $('button', item), ring: item.dataset.ring - 1, angle: parseFloat(item.style.getPropertyValue('--a')) * Math.PI / 180, x: 0, y: 0 }));
const tethers = [$('[data-tether]'), $('[data-tether-flow]')], pulse = $('[data-pulse]');
let active = agents.find(({ button }) => button.getAttribute('aria-pressed') === 'true');
let speed = 1, hovered = false, flash = 0, handoff = null;

function moveAgents(dt) {
  // Nobody has to chase an agent: the orbit slows down under the pointer and for the keyboard.
  const calm = handoff || hovered || agentList.querySelector(':focus-visible');
  speed = paused ? 0 : mix(speed, calm ? .12 : 1, 1 - Math.exp(-dt / 180));
  const cos = Math.cos(place.tilt), sin = Math.sin(place.tilt);
  for (const agent of agents) {
    const [rx, ry] = place.rings[agent.ring];
    if (!reduced.matches) agent.angle += dt * speed * (agent.ring ? 3.4e-5 : 5.6e-5);
    const x = Math.cos(agent.angle) * rx, y = Math.sin(agent.angle) * ry, depth = Math.sin(agent.angle);
    agent.x = x * cos - y * sin;
    agent.y = x * sin + y * cos;
    agent.item.style.translate = `calc(-50% + ${agent.x.toFixed(2)}px) calc(-50% + ${agent.y.toFixed(2)}px)`;
    agent.item.style.scale = (1 + depth * .07).toFixed(3);
    agent.item.style.zIndex = depth > 0 ? 2 : 1;
  }
  const cx = orbit.offsetWidth / 2, cy = orbit.offsetHeight / 2;
  const start = place.sun.r / (Math.hypot(active.x, active.y) || 1);
  for (const line of tethers) {
    line.setAttribute('x1', cx + active.x * start);
    line.setAttribute('y1', cy + active.y * start);
    line.setAttribute('x2', cx + active.x);
    line.setAttribute('y2', cy + active.y);
  }
  orbit.style.setProperty('--docked', reduced.matches || !place.wide ? 1 : star?.docked ?? 0);
  if (!paused) tethers[1].style.strokeDashoffset = -(performance.now() / 22) % 48;
  if (handoff) {
    handoff.t = clamp(handoff.t + dt / 850);
    const { from, to, t } = handoff, head = smooth(t) * 1.3;
    pulse.setAttribute('d', `M${cx + from.x} ${cy + from.y}Q${cx} ${cy} ${cx + to.x} ${cy + to.y}`);
    pulse.style.strokeDasharray = `${Math.min(head, .3)} 2`;
    pulse.style.strokeDashoffset = -(head - .3 > 0 ? head - .3 : 0);
    flash = Math.sin(t * Math.PI);
    if (t === 1) { handoff = null; pulse.style.strokeDasharray = '0 2'; }
  }
}

function handOff(to) {
  if (to === active) return;
  const from = active;
  active = to;
  for (const { button } of agents) button.setAttribute('aria-pressed', button === to.button);
  $('[data-handoff]').textContent = to.button.dataset.agent;
  $('[data-handoff-say]').textContent = `Handed off to ${to.button.dataset.agent}`;
  if (!reduced.matches) handoff = { from, to, t: 0 };
  wake();
}
for (const agent of agents) agent.button.addEventListener('click', () => handOff(agent));
agentList.addEventListener('pointerenter', () => { hovered = true; });
agentList.addEventListener('pointerleave', () => { hovered = false; });

/* One loop draws the sky, and sleeps when nothing moves or the sky is out of view. */
let frame = 0, last = 0, drawn = 0, drawnAt = -1, time = 24, born = 0, slow = 0, patience = 2, quality = 1, star = null;
function wake() { if (!frame && !document.hidden) { last = 0; frame = requestAnimationFrame(tick); } }

function tick(now) {
  frame = 0;
  if (!place || scrollY > place.bottom) return;
  const dt = last ? Math.min(now - last, 100) : 16;
  last = now;
  born ||= now;
  if (!paused) time += dt / 1000;
  moveAgents(dt);

  // Easing works on the distance to the orbit, so a docked star keeps up with the page.
  // The canvas leaves with the agents, so from the end of the sky on the star stands still in it.
  const y = Math.min(scrollY, place.end), goal = starFor(y), orbitY = place.sun.top - y;
  goal.y -= orbitY;
  star ||= { ...goal };
  const pull = reduced.matches ? 1 : 1 - Math.exp(-dt / 60);
  let moving = false;
  for (const key of ['x', 'y', 'r', 'gain', 'docked']) {
    star[key] = mix(star[key], goal[key], pull);
    if (Math.abs(star[key] - goal[key]) > (key === 'gain' || key === 'docked' ? .003 : .1)) moving = true;
  }
  const dawn = reduced.matches ? 1 : clamp((now - born) / 1700), rise = 1 - (1 - dawn) ** 3;
  // Thirty pictures a second are enough for a surface this slow; scrolling gets every frame.
  if (drawStar && star.gain > .004 && (moving || dawn < 1 || handoff || y !== drawnAt || now - drawn > 32)) {
    // The far smaller sun is drawn sharper; it costs less than the horizon does.
    const scale = Math.min(devicePixelRatio, star.r < 200 ? 2 : place.wide ? .85 : 1) * quality;
    drawStar({ x: star.x, y: star.y + orbitY + (1 - rise) * 90, r: star.r, time, scale, gain: star.gain * rise * (1 + flash * .22) });
    drawn = now;
    drawnAt = y;
  }
  // A machine that cannot keep up gets fewer pixels, then a paused sky. Playing it again is up to its owner.
  if (dawn === 1 && !paused && patience) {
    slow = dt > 45 ? slow + 1 : Math.max(0, slow - .5);
    if (slow > 24) {
      slow = 0;
      quality = .6;
      if (!--patience) { setPaused(true); return; }
    }
  }
  if (moving || dawn < 1 || handoff || !paused) frame = requestAnimationFrame(tick);
}

/* Page scroll */
const nav = $('[data-nav]'), words = $('[data-words]'), live = $('[data-ascent]'), head = $('[data-ascent-head]'), nodes = $$('.ascent-nodes circle');
words.innerHTML = words.textContent.trim().split(/\s+/).map((word) => `<span>${word}</span>`).join(' ');
const lights = $$('span', words);
const shipLength = live.getTotalLength();
function onScroll() {
  nav.toggleAttribute('data-scrolled', scrollY > 12);
  if (!reduced.matches && place) {
    heroCopy.style.opacity = place.wide ? clamp(1 - (scrollY - 60) / (place.height * .36)) : '';
    const box = words.getBoundingClientRect(), lit = clamp((innerHeight * .86 - box.top) / (box.height / 2 + innerHeight * .34)) * (lights.length + 6);
    lights.forEach((word, i) => word.style.setProperty('--lit', clamp((lit - i) / 6).toFixed(2)));
    const chart = live.ownerSVGElement.getBoundingClientRect();
    if (chart.height) {
      const t = clamp((innerHeight * .95 - chart.top) / (innerHeight * .62)), at = live.getPointAtLength(t * shipLength);
      live.style.strokeDashoffset = 1 - t;
      head.setAttribute('cx', at.x);
      head.setAttribute('cy', at.y);
      nodes.forEach((node) => node.classList.toggle('ahead', node.cx.baseVal.value > at.x + 1));
    }
  }
  wake();
}

let queued = 0;
addEventListener('scroll', () => { queued ||= requestAnimationFrame(() => { queued = 0; onScroll(); }); }, { passive: true });
function layout() { measure(); onScroll(); }
new ResizeObserver(layout).observe(document.body);
addEventListener('resize', layout);
document.addEventListener('visibilitychange', () => { fly(); wake(); });
reduced.addEventListener('change', () => location.reload());
motionButton.addEventListener('click', () => setPaused(!paused));
layout();
setPaused(paused);

/* Menu on small screens */
const toggle = $('.nav-toggle'), menu = $('#menu');
function setMenu(open) {
  nav.toggleAttribute('data-open', open);
  toggle.setAttribute('aria-expanded', open);
  toggle.setAttribute('aria-label', open ? 'Close menu' : 'Open menu');
  $('use', toggle).setAttribute('href', open ? '#i-close' : '#i-menu');
}
toggle.addEventListener('click', () => setMenu(!nav.hasAttribute('data-open')));
menu.addEventListener('click', (event) => { if (event.target.closest('a')) setMenu(false); });
nav.addEventListener('keydown', (event) => { if (event.key === 'Escape' && nav.hasAttribute('data-open')) { setMenu(false); toggle.focus(); } });

/* Review tabs */
const tabs = $$('[role="tab"]');
function openTab(tab) {
  for (const each of tabs) {
    const on = each === tab;
    each.setAttribute('aria-selected', on);
    each.tabIndex = on ? 0 : -1;
    $(`#${each.getAttribute('aria-controls')}`).toggleAttribute('data-active', on);
  }
}
tabs.forEach((tab, i) => {
  tab.addEventListener('click', () => openTab(tab));
  tab.addEventListener('keydown', (event) => {
    const next = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: tabs.length - 1 }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    const target = tabs[(next + tabs.length) % tabs.length];
    openTab(target);
    target.focus();
  });
});

/* Copy the build commands */
const copy = $('[data-copy]'), copyLabel = $('span', copy), copySay = $('[data-copy-say]'), copyText = copyLabel.textContent;
let copyReset;
copy.addEventListener('click', async () => {
  let said = 'Copied to clipboard';
  try { await navigator.clipboard.writeText($('.terminal code').textContent); } catch { said = 'Clipboard copy failed'; getSelection().selectAllChildren($('.terminal code')); }
  copyLabel.textContent = copySay.textContent = said;
  clearTimeout(copyReset);
  copyReset = setTimeout(() => { copyLabel.textContent = copyText; copySay.textContent = ''; }, 2200);
});

/* The pointer lights the feature cards. */
$('[data-bento]').addEventListener('pointermove', (event) => {
  const card = event.target.closest('.card');
  if (!card) return;
  const box = card.getBoundingClientRect();
  card.style.setProperty('--mx', `${event.clientX - box.left}px`);
  card.style.setProperty('--my', `${event.clientY - box.top}px`);
});
