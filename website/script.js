const $ = (selector) => document.querySelector(selector);
const $$ = (selector) => [...document.querySelectorAll(selector)];
const calm = matchMedia('(prefers-reduced-motion: reduce)').matches;

/* Scroll: each scene gets --p from 0 to 1 and CSS does the rest. */
const progress = {
  exit: ({ top, height }) => -top / height,
  through: ({ top, height }) => (innerHeight - top) / height,
  rise: ({ top }) => (innerHeight - top) / innerHeight,
};
const scenes = $$('[data-scene]');
let queued = false;

function draw() {
  queued = false;
  const values = scenes.map((scene) => progress[scene.dataset.scene](scene.getBoundingClientRect()));
  scenes.forEach((scene, i) => scene.style.setProperty('--p', Math.min(1, Math.max(0, values[i])).toFixed(4)));
}

function queue() {
  if (!queued) requestAnimationFrame(draw);
  queued = true;
}

if (!calm) {
  document.documentElement.classList.add('js');
  const seen = new IntersectionObserver((entries) => {
    for (const { isIntersecting, target } of entries) {
      if (!isIntersecting) continue;
      target.classList.add('in');
      seen.unobserve(target);
    }
  }, { rootMargin: '0px 0px -12%' });
  $$('[data-in]').forEach((el) => seen.observe(el));
  addEventListener('scroll', queue, { passive: true });
  addEventListener('resize', queue);
  draw();
}

/* Repeat the tape so it always runs past both edges. */
for (let i = 0; i < 2; i++) {
  const copy = $('.track ul').cloneNode(true);
  copy.setAttribute('aria-hidden', 'true');
  $('.track').append(copy);
}

/* Sample search. It never reads or writes the system clipboard. */
const input = $('#query');
const status = $('.status');
const rows = $$('.row');
const idle = status.textContent;
const nameOf = (row) => row.querySelector('.name').textContent;
const shown = () => rows.filter((row) => !row.hidden);
let current = rows[0];

function mark(row) {
  current = row;
  rows.forEach((r) => r.setAttribute('aria-selected', r === row));
  if (row) input.setAttribute('aria-activedescendant', row.id);
  else input.removeAttribute('aria-activedescendant');
}

function filter() {
  const query = input.value.trim().toLowerCase();
  for (const row of rows) {
    row.hidden = !nameOf(row).toLowerCase().includes(query);
    row.classList.remove('picked');
  }
  const matches = shown();
  matches.forEach((row, i) => { row.querySelector('i').textContent = `⌘${i + 1}`; });
  mark(matches[0]);
  $('.empty').hidden = matches.length > 0;
  $('.clear').hidden = !input.value;
  status.textContent = query ? `${matches.length} of ${rows.length} sample clips` : idle;
}

function pick(row) {
  mark(row);
  rows.forEach((r) => r.classList.toggle('picked', r === row));
  status.textContent = `Picked “${nameOf(row)}”. In Clippy, press ⌘V to paste.`;
  if (calm) return;
  $('.finder').animate(
    [{ transform: 'none' }, { transform: 'translateY(-9%) rotate(5deg)' }, { transform: 'translateY(0) scale(1.05, .94)' }, { transform: 'none' }],
    { duration: 520, easing: 'ease-out' },
  );
}

function reset() {
  input.value = '';
  filter();
  input.focus();
}

input.addEventListener('input', filter);
input.addEventListener('keydown', (event) => {
  if (event.isComposing) return;
  const step = { ArrowDown: 1, ArrowUp: -1 }[event.key];
  const list = shown();
  if (step && list.length) {
    event.preventDefault();
    mark(list[(list.indexOf(current) + step + list.length) % list.length]);
  } else if (event.key === 'Enter' && current) pick(current);
  else if (event.key === 'Escape') reset();
});
rows.forEach((row) => {
  row.addEventListener('pointerenter', () => mark(row));
  row.addEventListener('click', () => pick(row));
});
$$('[data-reset]').forEach((button) => button.addEventListener('click', reset));
mark(current);

/* Press a real key and its printed twins go down too. */
const release = () => $$('kbd.down').forEach((key) => key.classList.remove('down'));
addEventListener('keydown', ({ code }) => {
  const name = code.replace(/(Left|Right)$/, '');
  $$('kbd').forEach((key) => key.dataset.key === name && key.classList.add('down'));
});
addEventListener('keyup', release);
addEventListener('blur', release);
