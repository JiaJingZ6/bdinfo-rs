/* BDInfo GUI — page logic.
 *
 * All state lives in the Rust backend; this file keeps only view state: which
 * playlist is selected, which boxes are ticked, and the current sort order.
 *
 * The page is embedded by `bdinfo-tauri`, which injects `window.__TAURI__`;
 * every action is a Tauri command, with no network requests involved.
 */
'use strict';

const $ = (id) => document.getElementById(id);

const state = {
  data: null,
  discId: null,
  known: new Set(),
  checked: new Set(),
  selected: null,
  sort: { key: null, dir: 1 },
  error: null,
  pollTimer: 0,
  tableKey: '',
  reportText: '',
  browse: null,
  emptyAction: 'browse',
  deepLinked: false,
};

/* ----------------------------------------------------------- small helpers */

const esc = (value) =>
  String(value ?? '').replace(/[&<>"']/g, (ch) => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  }[ch]));

/** `hh:mm:ss`, truncating fractional seconds like the original's TimeSpan. */
function formatLength(seconds) {
  if (!(seconds > 0)) return '—';
  const total = Math.floor(seconds);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return [h, m, s].map((v) => String(v).padStart(2, '0')).join(':');
}

/** `hh:mm:ss` from milliseconds, for the elapsed / remaining readout. */
function clock(ms) {
  if (!Number.isFinite(ms) || ms <= 0) return '00:00:00';
  const total = Math.round(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return [h, m, s].map((v) => String(v).padStart(2, '0')).join(':');
}

/** 1024-based units, matching the way Windows and the original GUI size files. */
function humanSize(bytes) {
  if (bytes === 0) return '0 bytes';
  const units = ['KB', 'MB', 'GB', 'TB'];
  let value = bytes;
  let unit = 'bytes';
  for (const next of units) {
    if (value < 1024) break;
    value /= 1024;
    unit = next;
  }
  return unit === 'bytes' ? `${value} bytes` : `${value.toFixed(2)} ${unit}`;
}

function formatBytes(bytes, human) {
  if (bytes === 0) return '0';
  return human ? humanSize(bytes) : `${bytes.toLocaleString('en-US')} bytes`;
}

function cssEscape(value) {
  if (window.CSS && typeof window.CSS.escape === 'function') return window.CSS.escape(value);
  return String(value).replace(/["\\]/g, '\\$&');
}

/* ---------------------------------------------------------------- transport */

/** Tauri injects `window.__TAURI__` when `withGlobalTauri` is on. */
const TAURI = window.__TAURI__;

/** Call a command, turning Tauri's string rejects into proper Errors. */
async function invoke(command, args = {}) {
  try {
    return await TAURI.core.invoke(command, args);
  } catch (err) {
    throw new Error(typeof err === 'string' ? err : (err && err.message) || 'Command failed');
  }
}

/** Every command but `report` answers with a JSON document. */
async function commandJson(command, args = {}) {
  return JSON.parse(await invoke(command, args));
}

function setError(message) {
  state.error = message || null;
  const el = $('source-error');
  el.textContent = state.error || '';
  el.hidden = !state.error;
}

function schedulePoll() {
  clearTimeout(state.pollTimer);
  if (state.data && state.data.scan && state.data.scan.state === 'running') {
    state.pollTimer = setTimeout(refresh, 250);
  }
}

async function refresh() {
  try {
    onState(await commandJson('get_state'));
  } catch (err) {
    setError(err.message);
  }
}

/* ------------------------------------------------------------------- state */

function onState(data) {
  const previousId = state.discId;
  state.data = data;
  const id = data.disc ? data.disc.root : null;

  if (id !== previousId) {
    state.discId = id;
    state.known = new Set();
    state.checked = new Set();
    state.selected = null;
    state.sort = { key: null, dir: 1 };
  }

  const names = new Set(data.playlists.map((playlist) => playlist.name));
  for (const name of names) {
    if (!state.known.has(name)) state.checked.add(name);
  }
  state.known = names;
  for (const name of [...state.checked]) {
    if (!names.has(name)) state.checked.delete(name);
  }
  if (!names.has(state.selected)) {
    state.selected = data.playlists.length ? data.playlists[0].name : null;
  }

  if (data.openError && !state.error) setError(data.openError);

  render();
  schedulePoll();
  handleDeepLink();
}

/* Deep links: `#report` or `#settings` opens that sheet once a disc is loaded. */
function handleDeepLink() {
  if (state.deepLinked) return;
  const hash = location.hash.slice(1);
  if (!hash) return;
  if (hash === 'report' && !$('btn-report').disabled) {
    state.deepLinked = true;
    openReport();
  } else if (hash === 'settings' && state.data) {
    state.deepLinked = true;
    openSettings();
  } else if (hash === 'browse') {
    state.deepLinked = true;
    openBrowse();
  }
}

function snapshotScroll() {
  const saved = {};
  for (const id of ['playlists-wrap', 'clips-wrap', 'streams-wrap']) {
    const el = $(id);
    if (el) saved[id] = el.scrollTop;
  }
  return saved;
}

function restoreScroll(saved) {
  for (const [id, top] of Object.entries(saved)) {
    const el = $(id);
    if (el) el.scrollTop = top;
  }
}

function tableKey(data) {
  return [
    data.path || '',
    JSON.stringify(data.playlists),
    JSON.stringify(data.settings),
    JSON.stringify(data.prefs),
    JSON.stringify(state.sort),
    state.selected || '',
    [...state.checked].sort().join(','),
  ].join('\u0001');
}

function render() {
  const data = state.data;
  if (!data) return;

  const key = tableKey(data);
  if (key === state.tableKey) {
    // Only the progress block changes while a scan runs.
    renderFooter(data);
    return;
  }
  state.tableKey = key;

  const scroll = snapshotScroll();
  renderTopbar(data);
  renderSource(data);
  renderSummary(data);
  renderPlaylists(data);
  renderLower(data);
  renderFooter(data);
  restoreScroll(scroll);
}

function renderTopbar(data) {
  $('brand-version').textContent = data.version || '';
  $('topbar-label').textContent = data.disc ? data.disc.label : '';
}

function renderSource(data) {
  const input = $('source-path');
  if (document.activeElement !== input && data.path) input.value = data.path;
  $('btn-rescan').disabled = !(data.disc && data.path);

  const errorEl = $('source-error');
  errorEl.textContent = state.error || '';
  errorEl.hidden = !state.error;
}

function renderSummary(data) {
  const summary = $('disc-summary');
  if (!data.disc) {
    summary.hidden = true;
    return;
  }
  const disc = data.disc;
  summary.hidden = false;
  $('sum-title').textContent = disc.title || '—';
  const folder = `${disc.bdmv}  (Disc Label: ${disc.label})`;
  $('sum-folder').textContent = folder;
  $('sum-folder').title = folder;
  $('sum-size').textContent = `${disc.size.toLocaleString('en-US')} bytes (${humanSize(disc.size)})`;
  $('sum-features').innerHTML = disc.features.length
    ? disc.features.map((feature) => `<span class="pill">${esc(feature)}</span>`).join('')
    : '<span class="pill pill-muted">No special features</span>';
}

function orderedPlaylists(playlists) {
  const { key, dir } = state.sort;
  if (!key) return [...playlists];
  return [...playlists].sort((a, b) => {
    let cmp;
    if (key === 'name') {
      cmp = a.name.localeCompare(b.name);
    } else {
      cmp = (a[key] > b[key]) - (a[key] < b[key]);
    }
    if (cmp === 0) cmp = a.name.localeCompare(b.name);
    return cmp * dir;
  });
}

function playlistRowHtml(playlist, data) {
  const selected = playlist.name === state.selected;
  const checked = state.checked.has(playlist.name);
  const human = data.prefs.humanSizes;
  const badge =
    data.prefs.showChapterCount && playlist.chapters > 1
      ? `<span class="cell-tag">[${String(playlist.chapters).padStart(2, '0')} Chapters]</span>`
      : '';

  return `<tr class="row row-selectable${selected ? ' is-selected' : ''}" data-name="${esc(playlist.name)}"
      tabindex="0" aria-selected="${selected}">
    <td class="cell-check"><input type="checkbox" data-check="${esc(playlist.name)}"
      ${checked ? 'checked' : ''} aria-label="Include ${esc(playlist.name)} in the scan"></td>
    <td class="cell-name col-name">${esc(playlist.name)}${badge}</td>
    <td class="num col-group">${playlist.group}</td>
    <td class="num col-length">${formatLength(playlist.length)}</td>
    <td class="num col-est">${playlist.estimated ? formatBytes(playlist.estimated, human) : '—'}</td>
    <td class="num col-meas">${formatBytes(playlist.measured, human)}</td>
  </tr>`;
}

function renderPlaylists(data) {
  const hasDisc = Boolean(data.disc);
  const hasPlaylists = data.playlists.length > 0;

  $('playlists-wrap').hidden = !hasPlaylists;
  $('empty-state').hidden = hasPlaylists;

  if (!hasPlaylists) {
    if (!hasDisc) {
      $('empty-title').textContent = 'No disc loaded';
      $('empty-body').textContent =
        'Choose a folder that contains a Blu-ray disc’s BDMV directory to inspect its playlists and streams.';
      $('btn-empty-choose').textContent = 'Choose Folder…';
      state.emptyAction = 'browse';
    } else {
      $('empty-title').textContent = 'No playlists to show';
      $('empty-body').textContent =
        'Every playlist on this disc is hidden by the current filters. Adjust the filters in Settings to see them.';
      $('btn-empty-choose').textContent = 'Open Settings…';
      state.emptyAction = 'settings';
    }
    $('selection-count').textContent = '';
  } else {
    $('playlist-rows').innerHTML = orderedPlaylists(data.playlists)
      .map((playlist) => playlistRowHtml(playlist, data))
      .join('');
    $('selection-count').textContent = `${state.checked.size} of ${data.playlists.length} selected`;
  }

  $('panel-actions').hidden = !hasPlaylists;
  $('btn-select-all').disabled = !hasPlaylists;
  $('btn-select-none').disabled = !hasPlaylists;

  for (const button of document.querySelectorAll('#playlist-table .sort-btn')) {
    const sorted = button.dataset.sort === state.sort.key;
    button.classList.toggle('is-sorted', sorted);
    button.dataset.dir = sorted ? (state.sort.dir > 0 ? 'asc' : 'desc') : '';
    button.closest('th').setAttribute(
      'aria-sort',
      sorted ? (state.sort.dir > 0 ? 'ascending' : 'descending') : 'none',
    );
  }
}

function renderLower(data) {
  const playlist = data.playlists.find((item) => item.name === state.selected);
  const lower = $('lower');
  if (!playlist) {
    lower.hidden = true;
    return;
  }
  lower.hidden = false;
  $('clips-sub').textContent = playlist.name;
  $('streams-sub').textContent = playlist.name;

  const human = data.prefs.humanSizes;

  $('clip-rows').innerHTML = playlist.clips
    .map((clip) => {
      const name = clip.angle > 0 ? `${clip.name} (${clip.angle})` : clip.name;
      return `<tr class="row">
        <td class="cell-name col-file">${esc(name)}</td>
        <td class="num col-idx">${clip.index}</td>
        <td class="num col-length">${formatLength(clip.length)}</td>
        <td class="num col-est">${clip.estimated ? formatBytes(clip.estimated, human) : '—'}</td>
        <td class="num col-meas">${formatBytes(clip.measured, human)}</td>
      </tr>`;
    })
    .join('');

  $('stream-rows').innerHTML = playlist.streams
    .map((stream) => {
      const rate = stream.bitRate > 0 ? `${Math.round(stream.bitRate / 1000)} kbps` : '—';
      return `<tr class="row">
        <td class="cell-name col-codec">${esc(stream.codec)}</td>
        <td class="col-lang">${esc(stream.language)}</td>
        <td class="num col-br">${rate}</td>
        <td class="col-desc" title="${esc(stream.description)}">${esc(stream.description)}</td>
      </tr>`;
    })
    .join('');
}

function remainingMs(scan) {
  if (!(scan.bytesDone > 0) || !(scan.bytesTotal > scan.bytesDone)) return null;
  const seconds = scan.elapsedMs / 1000;
  if (seconds <= 0) return null;
  const rate = scan.bytesDone / seconds;
  if (!(rate > 0)) return null;
  return ((scan.bytesTotal - scan.bytesDone) / rate) * 1000;
}

function renderFooter(data) {
  const scan = data.scan || { state: 'idle' };
  const statusEl = $('progress-status');
  const timingEl = $('progress-timing');
  const track = $('progress-track');
  const fill = $('progress-fill');
  const btnScan = $('btn-scan');
  const btnReport = $('btn-report');

  const hasDisc = Boolean(data.disc);
  const hasPlaylists = data.playlists.length > 0;
  const running = scan.state === 'running';

  btnScan.classList.toggle('btn-primary', !running);
  btnScan.classList.toggle('btn-cancel', running);
  btnScan.textContent = running ? 'Cancel Scan' : 'Scan Bitrates';
  btnScan.disabled = running ? false : !(hasDisc && state.checked.size > 0);
  btnReport.disabled = !(hasDisc && hasPlaylists) || running;

  if (running) {
    track.hidden = false;
    if (scan.pass === 'quick') {
      track.classList.add('is-indeterminate');
      fill.style.width = '';
      track.removeAttribute('aria-valuenow');
      statusEl.textContent = scan.file
        ? `Reading stream headers — ${scan.file} (${scan.fileIndex} of ${scan.fileCount})`
        : 'Reading stream headers…';
      timingEl.textContent = `${clock(scan.elapsedMs)} elapsed`;
    } else {
      track.classList.remove('is-indeterminate');
      const percent =
        scan.bytesTotal > 0 ? Math.min(100, (scan.bytesDone / scan.bytesTotal) * 100) : 0;
      fill.style.width = `${percent.toFixed(1)}%`;
      track.setAttribute('aria-valuenow', String(Math.round(percent)));
      statusEl.textContent = scan.file
        ? `Measuring ${scan.file} (${scan.fileIndex} of ${scan.fileCount})`
        : 'Measuring…';
      const remaining = remainingMs(scan);
      timingEl.textContent =
        remaining === null
          ? `${clock(scan.elapsedMs)} elapsed`
          : `${clock(remaining)} remaining · ${clock(scan.elapsedMs)} elapsed`;
    }
    return;
  }

  track.hidden = true;
  track.classList.remove('is-indeterminate');
  fill.style.width = '0%';
  timingEl.textContent = '';

  if (scan.state === 'done') {
    statusEl.textContent = `Measurement complete in ${clock(scan.elapsedMs)}.`;
  } else if (scan.state === 'cancelled') {
    statusEl.textContent = 'Scan cancelled. Nothing was kept.';
  } else if (scan.state === 'failed') {
    statusEl.textContent = scan.error || 'The scan failed.';
  } else if (!hasDisc) {
    statusEl.textContent = 'Open a disc to begin.';
  } else if (!hasPlaylists) {
    statusEl.textContent = 'No playlists pass the current filters.';
  } else {
    statusEl.textContent = `${data.playlists.length} playlist${data.playlists.length === 1 ? '' : 's'} ready to scan.`;
  }
}

function syncCheckedUi() {
  const data = state.data;
  if (!data) return;
  $('selection-count').textContent = `${state.checked.size} of ${data.playlists.length} selected`;
  renderFooter(data);
  state.tableKey = tableKey(data);
}

/* ---------------------------------------------------------------- actions */

async function openDisc(pathValue) {
  const value = (pathValue ?? $('source-path').value).trim();
  if (!value) {
    setError('Enter or choose a disc folder first.');
    return;
  }
  const button = $('btn-open');
  const label = button.textContent;
  button.disabled = true;
  button.textContent = 'Opening…';
  try {
    const data = await commandJson('open_disc', { path: value });
    setError(null);
    onState(data);
  } catch (err) {
    setError(err.message);
  } finally {
    button.disabled = false;
    button.textContent = label;
  }
}

async function toggleScan() {
  const data = state.data;
  if (!data) return;

  if (data.scan && data.scan.state === 'running') {
    try {
      onState(await commandJson('cancel_scan'));
    } catch (err) {
      setError(err.message);
    }
    return;
  }

  const names = [...state.checked];
  if (!names.length) return;
  try {
    const next = await commandJson('start_scan', { playlists: names });
    setError(null);
    onState(next);
  } catch (err) {
    setError(err.message);
  }
}

async function openReport() {
  const names = [...state.checked];
  try {
    state.reportText = await invoke('report', { playlists: names });
    $('report-text').textContent = state.reportText;
    $('report-sub').textContent = names.length
      ? `${names.length} playlist${names.length === 1 ? '' : 's'}`
      : 'Every playlist that passes the filters';
    $('dlg-report').showModal();
  } catch (err) {
    setError(err.message);
  }
}

async function copyReport() {
  const button = $('btn-report-copy');
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(state.reportText);
    } else {
      const area = document.createElement('textarea');
      area.value = state.reportText;
      document.body.appendChild(area);
      area.select();
      document.execCommand('copy');
      area.remove();
    }
    const label = button.textContent;
    button.textContent = 'Copied';
    setTimeout(() => { button.textContent = label; }, 1400);
  } catch {
    /* clipboard denied: the text is still selectable in the sheet */
  }
}

async function saveReport() {
  const label = (state.data && state.data.disc && state.data.disc.label) || 'disc';
  const safe = label.replace(/[^\w.-]+/g, '_');
  const button = $('btn-report-save');
  const caption = button.textContent;
  try {
    const saved = await invoke('save_report', {
      name: `BDInfo_${safe}.txt`,
      text: state.reportText,
    });
    if (saved) {
      button.textContent = 'Saved';
      setTimeout(() => { button.textContent = caption; }, 1400);
    }
  } catch (err) {
    setError(err.message);
  }
}

function openSettings() {
  const data = state.data;
  if (!data) return;
  const settings = data.settings;
  const prefs = data.prefs;

  $('set-filter-short').checked = settings.filterShort;
  $('set-min-length').value = String(Math.round(settings.minLength));
  $('set-min-length').disabled = !settings.filterShort;
  $('set-filter-looping').checked = settings.filterLooping;
  $('set-ssif').checked = settings.enableSsif;
  $('set-extended').checked = settings.extended;
  $('set-keep-order').checked = settings.keepOrder;
  $('set-diagnostics').checked = prefs.diagnostics;
  $('set-summary').checked = prefs.summary;
  $('set-chapters').checked = prefs.showChapterCount;
  $('set-human-sizes').checked = prefs.humanSizes;
  $('settings-note').hidden = data.scan.state !== 'done';

  $('dlg-settings').showModal();
}

async function pushSettings(patch) {
  const params = Object.entries(patch).map(([key, value]) => [
    key,
    typeof value === 'boolean' ? (value ? '1' : '0') : String(value),
  ]);
  try {
    const next = await commandJson('apply_settings', { params });
    onState(next);
    $('settings-note').hidden = next.scan.state !== 'done';
  } catch (err) {
    setError(err.message);
    if (state.data) openSettings();
  }
}

/* ----------------------------------------------------------------- browse */

/** Ask the OS shell for a folder or an .iso, then open what was chosen. */
async function chooseSource() {
  try {
    const picked = await invoke('pick_source');
    if (!picked) return;
    $('source-path').value = picked;
    await openDisc(picked);
  } catch (err) {
    // No native shell browser on this platform: keep the in-page chooser.
    openBrowse();
  }
}

/** In-page fallback: navigate folders, or click a .iso to open it. */
function openBrowse() {
  state.browse = null;
  $('dlg-browse').showModal();
  const start = (state.data && state.data.disc && state.data.disc.root) || '';
  loadBrowse(start);
}

async function loadBrowse(path) {
  try {
    state.browse = await commandJson('browse', { path: path || null });
    renderBrowse();
  } catch (err) {
    setError(err.message);
  }
}

function renderBrowse() {
  const listing = state.browse;
  if (!listing) return;

  $('browse-path').textContent = listing.path;
  $('browse-path').title = listing.path;
  $('browse-up').disabled = !listing.parent;
  $('browse-up').dataset.path = listing.parent || '';

  const items = listing.entries
    .map(
      (entry) => `<li>
        <button type="button" class="browse-row" data-path="${esc(entry.path)}"
                data-image="${entry.isImage ? '1' : '0'}">
          <svg class="browse-icon" viewBox="0 0 16 16" aria-hidden="true">
            <path d="M1.5 4.2c0-.6.5-1.1 1.1-1.1h3.2l1.4 1.4h6.2c.6 0 1.1.5 1.1 1.1v6.2c0 .6-.5 1.1-1.1 1.1H2.6c-.6 0-1.1-.5-1.1-1.1V4.2z"
              fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"/>
          </svg>
          <span class="browse-name">${esc(entry.name)}</span>
          ${entry.isDisc ? '<span class="pill">BDMV</span>' : ''}
          ${entry.isImage ? '<span class="pill">ISO</span>' : ''}
          <span class="browse-chevron" aria-hidden="true">›</span>
        </button>
      </li>`,
    )
    .join('');

  $('browse-list').innerHTML = items || '<li class="browse-empty">No folders or ISO images here.</li>';
  $('browse-hint').textContent = listing.isDisc
    ? 'This folder contains a BDMV directory.'
    : 'Choose a folder with BDMV, or pick a .iso image to open it directly.';
}

/* ------------------------------------------------------------------ wiring */

function bind() {
  // source
  $('btn-open').addEventListener('click', () => openDisc());
  $('source-path').addEventListener('keydown', (event) => {
    if (event.key === 'Enter') {
      event.preventDefault();
      openDisc();
    }
  });
  $('btn-browse').addEventListener('click', chooseSource);
  $('btn-rescan').addEventListener('click', () => {
    if (state.data && state.data.path) openDisc(state.data.path);
  });

  // playlist selection buttons
  $('btn-select-all').addEventListener('click', () => {
    if (!state.data) return;
    state.checked = new Set(state.data.playlists.map((playlist) => playlist.name));
    render();
  });
  $('btn-select-none').addEventListener('click', () => {
    state.checked.clear();
    render();
  });

  // playlist table
  const rows = $('playlist-rows');
  rows.addEventListener('click', (event) => {
    const row = event.target.closest('tr[data-name]');
    if (!row) return;
    if (event.target instanceof HTMLInputElement && event.target.type === 'checkbox') return;
    selectPlaylist(row.dataset.name);
  });
  rows.addEventListener('change', (event) => {
    const input = event.target;
    if (!(input instanceof HTMLInputElement) || input.type !== 'checkbox') return;
    if (input.checked) state.checked.add(input.dataset.check);
    else state.checked.delete(input.dataset.check);
    syncCheckedUi();
  });
  rows.addEventListener('keydown', (event) => {
    const row = event.target.closest('tr[data-name]');
    if (!row || event.target !== row) return;
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      selectPlaylist(row.dataset.name);
    } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const all = [...rows.querySelectorAll('tr[data-name]')];
      const next = all[all.indexOf(row) + (event.key === 'ArrowDown' ? 1 : -1)];
      if (!next) return;
      const name = next.dataset.name;
      selectPlaylist(name);
      const fresh = rows.querySelector(`tr[data-name="${cssEscape(name)}"]`);
      if (fresh) fresh.focus();
    }
  });

  for (const button of document.querySelectorAll('#playlist-table .sort-btn')) {
    button.addEventListener('click', () => {
      const key = button.dataset.sort;
      state.sort = state.sort.key === key ? { key, dir: -state.sort.dir } : { key, dir: 1 };
      render();
    });
  }

  // empty state
  $('btn-empty-choose').addEventListener('click', () => {
    if (state.emptyAction === 'settings') openSettings();
    else chooseSource();
  });

  // footer actions
  $('btn-scan').addEventListener('click', toggleScan);
  $('btn-report').addEventListener('click', openReport);
  $('btn-settings').addEventListener('click', () => {
    if (state.data) openSettings();
  });

  // report sheet
  $('btn-report-copy').addEventListener('click', copyReport);
  $('btn-report-save').addEventListener('click', saveReport);
  $('btn-report-close').addEventListener('click', () => $('dlg-report').close());

  // settings sheet
  $('btn-settings-close').addEventListener('click', () => $('dlg-settings').close());
  $('set-filter-short').addEventListener('change', (event) => {
    $('set-min-length').disabled = !event.target.checked;
    pushSettings({ filterShort: event.target.checked });
  });
  $('set-min-length').addEventListener('change', (event) => {
    const value = Number(event.target.value);
    if (!Number.isFinite(value) || value < 0) {
      event.target.value = String(Math.round(state.data.settings.minLength));
      return;
    }
    pushSettings({ minLength: value });
  });
  $('set-filter-looping').addEventListener('change', (event) => pushSettings({ filterLooping: event.target.checked }));
  $('set-ssif').addEventListener('change', (event) => pushSettings({ enableSsif: event.target.checked }));
  $('set-extended').addEventListener('change', (event) => pushSettings({ extended: event.target.checked }));
  $('set-keep-order').addEventListener('change', (event) => pushSettings({ keepOrder: event.target.checked }));
  $('set-diagnostics').addEventListener('change', (event) => pushSettings({ diagnostics: event.target.checked }));
  $('set-summary').addEventListener('change', (event) => pushSettings({ summary: event.target.checked }));
  $('set-chapters').addEventListener('change', (event) => pushSettings({ chapters: event.target.checked }));
  $('set-human-sizes').addEventListener('change', (event) => pushSettings({ humanSizes: event.target.checked }));

  // browse sheet
  $('browse-list').addEventListener('click', (event) => {
    const button = event.target.closest('.browse-row');
    if (!button) return;
    if (button.dataset.image === '1') {
      $('dlg-browse').close();
      $('source-path').value = button.dataset.path;
      openDisc(button.dataset.path);
      return;
    }
    loadBrowse(button.dataset.path);
  });
  $('browse-up').addEventListener('click', (event) => {
    const parent = event.currentTarget.dataset.path;
    if (parent) loadBrowse(parent);
  });
  $('browse-cancel').addEventListener('click', () => $('dlg-browse').close());
  $('browse-choose').addEventListener('click', () => {
    const path = state.browse ? state.browse.path : '';
    $('dlg-browse').close();
    if (path) {
      $('source-path').value = path;
      openDisc(path);
    }
  });

  // keyboard shortcuts
  window.addEventListener('keydown', (event) => {
    if (!(event.ctrlKey || event.metaKey)) return;
    const key = event.key.toLowerCase();
    if (key === 'o') {
      event.preventDefault();
      chooseSource();
    } else if (key === 'r') {
      if (state.data && state.data.path) {
        event.preventDefault();
        openDisc(state.data.path);
      }
    } else if (event.key === 'Enter') {
      event.preventDefault();
      toggleScan();
    }
  });
}

function selectPlaylist(name) {
  if (state.selected === name) return;
  state.selected = name;
  if (state.data) {
    for (const row of $('playlist-rows').querySelectorAll('tr[data-name]')) {
      const on = row.dataset.name === name;
      row.classList.toggle('is-selected', on);
      row.setAttribute('aria-selected', String(on));
    }
    renderLower(state.data);
  }
}

bind();
refresh();
