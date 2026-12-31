// The status window's small share of the work: it shows what the
// companion tells it and calls back the four things it offers. Everything
// else — the helper, pairing, the token — stays in native code.

const { listen } = window.__TAURI__.event;
const { invoke } = window.__TAURI__.core;

const $ = (id) => document.getElementById(id);
const log = $('log');
const lines = [];

// The one line of red the window can show, when something it asked for
// did not happen.
let complaining = null;
const complain = (error) => {
  const note = $('error');
  note.textContent = String(error);
  note.classList.remove('hidden');
  clearTimeout(complaining);
  complaining = setTimeout(() => note.classList.add('hidden'), 6000);
};

// The log shows the last while of what the helper said, and follows it
// down unless the reader has scrolled up to look at something.
listen('helper-log', ({ payload }) => {
  const atBottom = log.scrollTop + log.clientHeight >= log.scrollHeight - 8;
  for (const line of payload.split('\n')) lines.push(line);
  while (lines.length > 300) lines.shift();
  log.textContent = lines.join('\n');
  if (atBottom) log.scrollTop = log.scrollHeight;
});

function render(status) {
  $('dot').classList.toggle('running', status.running);
  $('status').textContent = status.note || 'Starting…';
  $('retry').classList.toggle('hidden', status.running);
  const row = (text) => {
    const item = document.createElement('li');
    item.textContent = text;
    return item;
  };
  $('requests').replaceChildren(...Object.values(status.pending).map(({ label, origin, request, code }) => {
    const item = row(label + ' · ' + origin + ' · ' + request);
    const digits = document.createElement('strong');
    digits.textContent = code;
    item.append(digits);
    return item;
  }));
  $('devices').replaceChildren(...status.devices.map(({ id, label, origin }) => {
    const item = row(label + ' · ' + origin + ' · ' + id.slice(0, 6));
    const revoke = document.createElement('button');
    revoke.textContent = 'Revoke';
    revoke.onclick = () => invoke('revoke', { id }).catch(complain);
    item.append(revoke);
    return item;
  }));
  if (!status.devices.length) $('devices').append(row('No browsers paired yet'));
}
listen('helper-status', ({ payload }) => render(payload))
  .then(() => invoke('snapshot')).then(render).catch(complain);
$('retry').onclick = () => invoke('retry_helper').catch(complain);
$('reset').onclick = () => {
  const button = $('reset');
  if (button.dataset.confirm) {
    invoke('revoke', { id: 'all' }).catch(complain);
    delete button.dataset.confirm;
    button.textContent = 'Revoke all';
  } else {
    button.dataset.confirm = 'yes';
    button.textContent = 'Confirm revoke all';
    setTimeout(() => {
      delete button.dataset.confirm;
      button.textContent = 'Revoke all';
    }, 4000);
  }
};

$('quit').onclick = () => invoke('quit');

invoke('starts_at_login').then((on) => {
  $('autostart').checked = on;
});
$('autostart').onchange = () =>
  invoke('set_start_at_login', { enable: $('autostart').checked }).catch(() => {
    $('autostart').checked = !$('autostart').checked;
  });
