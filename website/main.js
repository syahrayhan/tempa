(() => {
  'use strict';
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => Array.from(r.querySelectorAll(s));
  const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const root = document.documentElement;

  /* ---------- nav: scrolled state, progress bar, mobile menu ---------- */
  const nav = $('#nav');
  const progress = $('#progress');
  let ticking = false;
  const onScroll = () => {
    if (ticking) return;
    ticking = true;
    requestAnimationFrame(() => {
      const y = window.scrollY;
      nav.classList.toggle('scrolled', y > 12);
      const max = document.body.scrollHeight - window.innerHeight;
      progress.style.transform = `scaleX(${max > 0 ? Math.min(1, y / max) : 0})`;
      ticking = false;
    });
  };
  window.addEventListener('scroll', onScroll, { passive: true });
  onScroll();

  const menuBtn = $('#menubtn');
  const closeMenu = () => { nav.classList.remove('open'); menuBtn.setAttribute('aria-expanded', 'false'); menuBtn.setAttribute('aria-label', 'Open menu'); };
  menuBtn.addEventListener('click', () => {
    const open = !nav.classList.contains('open');
    nav.classList.toggle('open', open);
    menuBtn.setAttribute('aria-expanded', String(open));
    menuBtn.setAttribute('aria-label', open ? 'Close menu' : 'Open menu');
  });
  $$('#navlinks a').forEach((a) => a.addEventListener('click', closeMenu));

  /* ---------- reveal on scroll ---------- */
  const reveal = $$('.rv');
  if ('IntersectionObserver' in window && !reduced) {
    const io = new IntersectionObserver((entries) => {
      entries.forEach((e) => { if (e.isIntersecting) { e.target.classList.add('on'); io.unobserve(e.target); } });
    }, { rootMargin: '0px 0px -8% 0px', threshold: 0.08 });
    reveal.forEach((el) => io.observe(el));
  } else {
    reveal.forEach((el) => el.classList.add('on'));
  }

  /* ---------- run timers only while visible ---------- */
  const whenVisible = (el, start, stop) => {
    if (!('IntersectionObserver' in window)) { start(); return; }
    new IntersectionObserver(([e]) => (e.isIntersecting ? start() : stop()), { threshold: 0.15 }).observe(el);
  };

  /* ---------- hero: rotating agent name ---------- */
  const words = ['Claude Code', 'Codex', 'Gemini CLI', 'Antigravity', 'OpenCode', 'Kiro', 'Cursor', 'any ACP agent'];
  const swap = $('#swap');
  if (!reduced) {
    let wi = 0;
    setInterval(() => {
      if (document.hidden) return;
      wi = (wi + 1) % words.length;
      swap.innerHTML = '';
      const s = document.createElement('span');
      s.textContent = words[wi];
      swap.appendChild(s);
    }, 2400);
  }

  /* ---------- hero: streaming thread ---------- */
  const steps = $$('#stream .step[data-s]');
  const planRows = $$('#stream .plan [data-p]');
  const LAST = 6;
  let step = -1;
  let heroTimer = null;
  const render = () => {
    steps.forEach((el) => el.classList.toggle('show', Number(el.dataset.s) <= step));
    planRows.forEach((el) => el.classList.toggle('ok', Number(el.dataset.p) <= step));
  };
  const tick = () => {
    step = step >= LAST + 5 ? -1 : step + 1;
    if (step === -1) handoff.classList.remove('show');
    render();
  };
  const mock = $('#mock');
  if (reduced) { step = LAST; render(); } else {
    whenVisible(mock, () => { if (!heroTimer) heroTimer = setInterval(tick, 850); }, () => { clearInterval(heroTimer); heroTimer = null; });
  }

  /* subtle tilt on the mock */
  if (!reduced && window.matchMedia('(hover: hover)').matches) {
    mock.addEventListener('pointermove', (e) => {
      const r = mock.getBoundingClientRect();
      const x = (e.clientX - r.left) / r.width - 0.5;
      const y = (e.clientY - r.top) / r.height - 0.5;
      mock.style.transform = `perspective(1600px) rotateX(${(-y * 3).toFixed(2)}deg) rotateY(${(x * 4).toFixed(2)}deg)`;
    });
    mock.addEventListener('pointerleave', () => { mock.style.transform = ''; });
  }

  /* agent picker = handoff demo */
  const agents = [
    { name: 'Claude Code', model: 'Claude Opus 4.6 · high' },
    { name: 'Codex', model: 'GPT-5.4 · high' },
    { name: 'Gemini CLI', model: 'Gemini 2.5 Pro' },
    { name: 'OpenCode', model: 'default model' },
  ];
  let current = 0;
  const handoff = $('#handoff');
  const handoffText = $('#handoff-text');
  handoff.hidden = false;
  $$('.agent-chip').forEach((btn) => btn.addEventListener('click', () => {
    const i = Number(btn.dataset.agent);
    if (i === current) return;
    const from = agents[current].name;
    current = i;
    $$('.agent-chip').forEach((b) => b.setAttribute('aria-pressed', String(b === btn)));
    $('#model').textContent = agents[i].model;
    handoffText.textContent = `Handed off from ${from} to ${agents[i].name}. The full thread came along, mid-conversation.`;
    if (step < LAST) { step = LAST; render(); }
    handoff.classList.remove('show');
    void handoff.offsetWidth;
    handoff.classList.add('show');
    $('#ho-a .logo').textContent = btn.querySelector('.mono-ic').textContent;
  }));

  /* ---------- agents marquee ---------- */
  const agentList = [
    ['Claude Code', 'CC', '#f0a875', 'npx …/claude-agent-acp'],
    ['Codex', 'Cx', '#9fb4c7', 'npx …/codex-acp'],
    ['Antigravity', 'AG', '#8ab4f8', 'agy acp'],
    ['Gemini CLI', 'Gm', '#a8c7fa', 'gemini --acp'],
    ['OpenCode', 'OC', '#c9d1d9', 'opencode acp'],
    ['Kiro', 'Ki', '#b794f6', 'kiro-cli acp'],
    ['Cursor', 'Cu', '#d4d4d8', 'cursor-agent acp'],
    ['Fx', 'Fx', '#7dd3a8', 'fx acp'],
    ['Pi', 'Pi', '#f4c06a', 'pi --acp'],
    ['Custom ACP', '+', '', 'any binary, your args'],
  ];
  const tile = ([name, mono, hue, cmd]) => {
    const d = document.createElement('div');
    d.className = 'agent';
    if (hue) d.style.setProperty('--hue', hue);
    const logo = document.createElement('span');
    logo.className = hue ? 'logo' : 'logo outline';
    logo.setAttribute('aria-hidden', 'true');
    logo.textContent = mono;
    const t = document.createElement('div');
    const b = document.createElement('b'); b.textContent = name;
    const c = document.createElement('code'); c.textContent = cmd;
    t.append(b, c);
    d.append(logo, t);
    return d;
  };
  const fill = (track, list, hidden) => {
    // two copies so the -50% loop is seamless; the copy is hidden from screen readers
    [false, true].forEach((dup) => list.forEach((a) => {
      const el = tile(a);
      if (dup || hidden) el.setAttribute('aria-hidden', 'true');
      track.appendChild(el);
    }));
  };
  fill($('#track1'), agentList, false);
  fill($('#track2'), agentList.slice(5).concat(agentList.slice(0, 5)), true);

  /* ---------- feature tabs ---------- */
  const tabs = $$('#tablist [role="tab"]');
  const panels = tabs.map((t) => document.getElementById(t.getAttribute('aria-controls')));
  panels.forEach((p) => { p.hidden = false; });
  const DUR = 7000;
  let tab = 0;
  let auto = !reduced;
  let tabTimer = null;
  const select = (i, focus) => {
    tab = (i + tabs.length) % tabs.length;
    tabs.forEach((t, j) => {
      const on = j === tab;
      t.setAttribute('aria-selected', String(on));
      t.tabIndex = on ? 0 : -1;
      const bar = t.querySelector('.bar');
      bar.classList.remove('run');
      if (on && auto) { void bar.offsetWidth; bar.style.setProperty('--dur', DUR + 'ms'); bar.classList.add('run'); }
      panels[j].classList.toggle('on', on);
      panels[j].setAttribute('aria-hidden', String(!on));
      panels[j].inert = !on;
    });
    if (focus) tabs[tab].focus();
  };
  const stopAuto = () => { auto = false; clearInterval(tabTimer); tabTimer = null; $$('#tablist .bar').forEach((b) => b.classList.remove('run')); };
  tabs.forEach((t, i) => {
    t.addEventListener('click', () => { stopAuto(); select(i); });
    t.addEventListener('keydown', (e) => {
      const k = e.key;
      if (k === 'ArrowDown' || k === 'ArrowRight') { e.preventDefault(); stopAuto(); select(tab + 1, true); }
      if (k === 'ArrowUp' || k === 'ArrowLeft') { e.preventDefault(); stopAuto(); select(tab - 1, true); }
      if (k === 'Home') { e.preventDefault(); stopAuto(); select(0, true); }
      if (k === 'End') { e.preventDefault(); stopAuto(); select(tabs.length - 1, true); }
    });
  });
  select(0);
  if (auto) {
    whenVisible($('#tablist'), () => {
      if (!auto || tabTimer) return;
      select(tab);
      tabTimer = setInterval(() => { if (auto && !document.hidden) select(tab + 1); }, DUR);
    }, () => { clearInterval(tabTimer); tabTimer = null; });
  }

  /* review: click a line to comment, then send */
  const comment = $('#comment');
  const sent = $('#sent');
  const sendc = $('#sendc');
  $$('.dl').forEach((line) => line.addEventListener('click', () => {
    stopAuto();
    $$('.dl').forEach((l) => l.classList.toggle('sel', l === line));
    line.after(comment);
    comment.classList.remove('on'); void comment.offsetWidth; comment.classList.add('on');
    sent.classList.remove('on'); sendc.hidden = false;
  }));
  sendc.addEventListener('click', () => {
    sendc.hidden = true;
    sent.querySelector('svg').nextSibling.textContent = `Sent to ${agents[current].name}`;
    sent.classList.add('on');
  });

  /* memory: change the code, watch the note go stale */
  const editBtn = $('#editcode');
  const badge = $('#badge');
  const memcard = $('#memcard');
  const chg = $('#chg');
  let stale = false;
  editBtn.addEventListener('click', () => {
    stopAuto();
    stale = !stale;
    chg.textContent = stale ? '50' : '20';
    chg.style.color = stale ? 'var(--amber)' : '';
    badge.className = 'badge ' + (stale ? 'stale' : 'fresh');
    badge.textContent = stale ? '● Stale, code changed' : '● Fresh';
    memcard.classList.toggle('isstale', stale);
    editBtn.textContent = stale ? 'Update the note' : 'Change the code';
  });

  /* ---------- command palette ---------- */
  const commands = [
    ['/plan', 'Switch to Plan mode'], ['/default', 'Switch to Default mode'], ['/review', 'Open Diff Review'],
    ['/memory', 'Open project memory'], ['/remember', 'Remember a note for all agents in this project'],
    ['/explorer', 'Toggle the file explorer'], ['/terminal', 'Toggle the terminal'], ['/settings', 'Open Settings'],
    ['/fork', 'Fork the current thread'], ['/push', 'Push the current branch'], ['/new', 'Start a new chat'],
    ['/delegate', 'Delegate a task to a subagent thread'], ['/clear', 'Clear the composer and attachments'],
    ['/rename', 'Rename the open thread'], ['/export', 'Export the thread as Markdown'],
    ['/model', 'List models, or switch with /model <name>'], ['/agent', 'List agents, or switch with /agent <name>'],
  ];
  const palq = $('#palq');
  const pallist = $('#pallist');
  const toast = $('#paltoast');
  let matches = [];
  let active = 0;
  const isMac = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);
  $('#palkbd').textContent = isMac ? '⌘K' : 'Ctrl K';
  const drawList = () => {
    const q = palq.value.trim().toLowerCase();
    const term = q.replace(/^\//, '');
    matches = commands.filter(([n, d]) => !term || n.slice(1).includes(term) || d.toLowerCase().includes(term));
    if (active >= matches.length) active = 0;
    pallist.textContent = '';
    if (!matches.length) {
      const li = document.createElement('li'); li.className = 'empty'; li.textContent = 'No command matches';
      pallist.appendChild(li);
      palq.removeAttribute('aria-activedescendant');
      return;
    }
    matches.slice(0, 7).forEach(([n, d], i) => {
      const li = document.createElement('li');
      li.id = 'pal-' + i;
      li.setAttribute('role', 'option');
      li.setAttribute('aria-selected', String(i === active));
      if (i === active) li.className = 'act';
      li.style.animationDelay = i * 25 + 'ms';
      const c = document.createElement('code'); c.textContent = n;
      const s = document.createElement('span'); s.textContent = d;
      li.append(c, s);
      li.addEventListener('mouseenter', () => { active = i; mark(); });
      li.addEventListener('click', () => { active = i; run(); });
      pallist.appendChild(li);
    });
    palq.setAttribute('aria-activedescendant', 'pal-' + active);
  };
  const mark = () => {
    $$('li[role="option"]', pallist).forEach((li, i) => { li.classList.toggle('act', i === active); li.setAttribute('aria-selected', String(i === active)); });
    palq.setAttribute('aria-activedescendant', 'pal-' + active);
  };
  const run = () => {
    const m = matches[active];
    if (!m) return;
    toast.textContent = `✓ Ran ${m[0]}: ${m[1]}`;
  };
  palq.addEventListener('input', () => { active = 0; drawList(); });
  palq.addEventListener('keydown', (e) => {
    const n = Math.min(matches.length, 7);
    if (e.key === 'ArrowDown' && n) { e.preventDefault(); active = (active + 1) % n; mark(); }
    else if (e.key === 'ArrowUp' && n) { e.preventDefault(); active = (active - 1 + n) % n; mark(); }
    else if (e.key === 'Enter') { e.preventDefault(); run(); }
    else if (e.key === 'Escape') { palq.value = ''; active = 0; drawList(); }
  });
  drawList();
  // ⌘K / Ctrl+K jumps to the palette demo, like in the app
  document.addEventListener('keydown', (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      $('#palette').scrollIntoView({ behavior: reduced ? 'auto' : 'smooth', block: 'center' });
      setTimeout(() => palq.focus({ preventScroll: true }), reduced ? 0 : 350);
    }
  });

  /* ---------- terminal typing ---------- */
  const term = $('#term');
  const script = [
    ['cmd', 'cargo test -p tempa-git'],
    ['out', '   Compiling tempa-git v0.1.0'],
    ['out', 'test worktree::create_and_remove ... ok'],
    ['out', 'test diff::revert_hunk ... ok'],
    ['ok', 'test result: ok. all tests passed'],
  ];
  const drawTerm = (lines, typing) => {
    term.textContent = '';
    lines.forEach(([kind, text], i) => {
      const row = document.createElement('div');
      if (kind === 'cmd') { const p = document.createElement('span'); p.className = 'p'; p.textContent = '❯ '; row.appendChild(p); }
      const t = document.createElement('span');
      t.textContent = text;
      if (kind === 'ok') t.style.color = 'var(--green)';
      row.appendChild(t);
      if (i === lines.length - 1 && typing !== false) { const c = document.createElement('span'); c.className = 'cur'; row.appendChild(c); }
      term.appendChild(row);
    });
  };
  if (reduced) { drawTerm(script, false); } else {
    let li = 0, ci = 0, termTimer = null;
    const termTick = () => {
      if (li >= script.length) {
        drawTerm(script.concat([['cmd', '']]));
        clearInterval(termTimer); termTimer = null;
        setTimeout(() => { li = 0; ci = 0; if (termOn) termTimer = setInterval(termTick, 45); }, 2600);
        return;
      }
      const [kind, text] = script[li];
      if (kind === 'cmd' && ci < text.length) { ci++; drawTerm(script.slice(0, li).concat([[kind, text.slice(0, ci)]])); return; }
      li++; ci = 0;
      drawTerm(script.slice(0, li));
    };
    let termOn = false;
    whenVisible(term, () => { termOn = true; if (!termTimer) termTimer = setInterval(termTick, 45); }, () => { termOn = false; clearInterval(termTimer); termTimer = null; });
  }

  /* CI check flips to green */
  const ci3 = $('#ci3'), ci3t = $('#ci3t');
  if (reduced) { ci3.classList.add('ok'); ci3t.textContent = '2m 03s'; } else {
    setInterval(() => {
      const ok = !ci3.classList.contains('ok');
      ci3.classList.toggle('ok', ok);
      ci3t.textContent = ok ? '2m 03s' : 'running';
    }, 3200);
  }

  /* permission modes */
  const modeText = [
    'The agent asks before every edit and command.',
    'Verified file edits go through on their own. Commands still ask.',
    'The agent works on its own and asks only for risky steps.',
    'No prompts at all. Best inside an isolated worktree.',
  ];
  $$('#modes button').forEach((b) => b.addEventListener('click', () => {
    $$('#modes button').forEach((x) => x.setAttribute('aria-pressed', String(x === b)));
    $('#modedesc').textContent = modeText[Number(b.dataset.m)];
  }));

  /* spotlight that follows the pointer on cards */
  $$('.card').forEach((card) => card.addEventListener('pointermove', (e) => {
    const r = card.getBoundingClientRect();
    card.style.setProperty('--mx', `${e.clientX - r.left}px`);
    card.style.setProperty('--my', `${e.clientY - r.top}px`);
  }));

  /* ---------- themes (values from crates/tempa-desktop/src/theme.rs) ---------- */
  const themes = [
    { name: 'Tempa Forge', bg: '#121418', fg: '#f3f5f8', ac: '#f0883e', acfg: '#111317' },
    { name: 'Tempa Neutral', bg: '#1c1c1c', fg: '#f3f3f3', ac: '#f3f3f3', acfg: '#141414' },
    { name: 'One Dark', bg: '#282c33', fg: '#dce0e5', ac: '#74ade8', acfg: '#1c2026' },
    { name: 'Tokyo Night', bg: '#1a1b26', fg: '#c0caf5', ac: '#7aa2f7', acfg: '#16161e' },
    { name: 'Catppuccin Mocha', bg: '#1e1e2e', fg: '#cdd6f4', ac: '#89b4fa', acfg: '#11111b' },
    { name: 'Gruvbox Dark', bg: '#282828', fg: '#ebdbb2', ac: '#83a598', acfg: '#1d2021' },
    { name: 'Solarized Light', bg: '#fdf6e3', fg: '#586e75', ac: '#268bd2', acfg: '#fdf6e3' },
  ];
  const sw = $('#swatches');
  const preview = $('#preview');
  const applyTheme = (i) => {
    const t = themes[i];
    // Solarized Light's accent is too dark for this dark page's text, so lift it a little here.
    root.style.setProperty('--ac', i === 6 ? '#4aa3e6' : t.ac);
    root.style.setProperty('--ac-fg', i === 6 ? '#0b0d10' : (i === 1 ? '#141414' : '#111317'));
    preview.style.background = t.bg;
    preview.style.color = t.fg;
    preview.style.setProperty('--pv-ac', t.ac);
    preview.style.setProperty('--pv-acfg', t.acfg);
    $('#pvname').textContent = t.name;
    $$('.sw', sw).forEach((b, j) => b.setAttribute('aria-pressed', String(j === i)));
  };
  themes.forEach((t, i) => {
    const b = document.createElement('button');
    b.className = 'sw';
    b.type = 'button';
    b.setAttribute('aria-pressed', 'false');
    const chips = document.createElement('span'); chips.className = 'chips'; chips.setAttribute('aria-hidden', 'true');
    [t.bg, t.ac].forEach((c) => { const x = document.createElement('i'); x.style.background = c; chips.appendChild(x); });
    const label = document.createElement('span'); label.textContent = t.name;
    b.append(chips, label);
    b.addEventListener('click', () => applyTheme(i));
    sw.appendChild(b);
  });
  applyTheme(0);

  /* ---------- copy build command ---------- */
  const copyBtn = $('#copy');
  copyBtn.addEventListener('click', async () => {
    const text = 'git clone https://github.com/syahrayhan/tempa && cd tempa && cargo run --bin tempa';
    try { await navigator.clipboard.writeText(text); copyBtn.textContent = 'Copied'; }
    catch { const r = document.createRange(); r.selectNodeContents($('#snip')); const s = getSelection(); s.removeAllRanges(); s.addRange(r); copyBtn.textContent = 'Selected'; }
    setTimeout(() => { copyBtn.textContent = 'Copy'; }, 1800);
  });
})();
