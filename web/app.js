'use strict';

const $ = (id) => document.getElementById(id);
const categories = ['마감월 발생분', '두 달 뒤 정산', '기초이월 그대로', '이상거래'];
const formatMoney = new Intl.NumberFormat('ko-KR');
const state = { report: null, view: 'typed', visible: [], selected: new Set(), vendorRows: [] };
let notificationTimer;
let files = [];
let analyzing = false;
let ledgerRequest;

function notice(message) {
  const el = $('notification');
  el.textContent = message;
  el.hidden = false;
  clearTimeout(notificationTimer);
  notificationTimer = setTimeout(() => { el.hidden = true; }, 5700);
}

function showError(message = '') {
  if (message && $('review-form').hidden) { notice(message); return; }
  $('review-error').textContent = message;
  $('review-error').hidden = !message;
}

function renderFiles() {
  $('file-list').hidden = files.length === 0;
  $('file-list').replaceChildren(...files.map((file, i) => {
    const item = node('li');
    const name = node('span', file.name);
    name.title = file.name;
    const remove = node('button', '×', 'file-remove');
    remove.type = 'button';
    remove.disabled = analyzing;
    remove.setAttribute('aria-label', `${file.name} 제거`);
    remove.addEventListener('click', () => {
      files.splice(i, 1);
      showError();
      renderFiles();
      $('files').focus();
    });
    item.append(name, remove);
    return item;
  }));
  $('files').disabled = analyzing;
  $('analyze-button').disabled = analyzing || files.length !== 2;
}

function takeFiles(incoming) {
  if (!incoming.length || analyzing || $('vendor-dialog').open) return;
  if (incoming.some((file) => !/\.xls[xm]?$/i.test(file.name))) {
    showError('엑셀 파일(.xls, .xlsx, .xlsm)을 넣으세요.');
    return;
  }
  const wasShowingResults = state.report !== null;
  const next = incoming.length >= 2 || wasShowingResults ? incoming : [...files, ...incoming];
  if (next.length > 2) {
    showError('파일 두 개를 넣으세요. 바꿀 파일은 ×를 눌러 빼세요.');
    return;
  }
  if (next.length === 2 && next[0].name === next[1].name
    && next[0].size === next[1].size && next[0].lastModified === next[1].lastModified) {
    showError('같은 파일이 들어왔습니다. 두 종류의 원장을 하나씩 넣으세요.');
    return;
  }
  files = next;
  state.report = null;
  $('results').hidden = true;
  $('review-form').hidden = false;
  if (wasShowingResults) setDesktopScreen('intake');
  showError();
  renderFiles();
}

$('files').addEventListener('change', (event) => {
  takeFiles([...event.target.files]);
  event.target.value = '';
});

window.addEventListener('dragover', (event) => {
  if (!event.dataTransfer.types.includes('Files')) return;
  event.preventDefault();
  if (!analyzing) $('dropzone').classList.add('dragging');
});
window.addEventListener('dragleave', (event) => {
  if (!event.relatedTarget) $('dropzone').classList.remove('dragging');
});
window.addEventListener('drop', (event) => {
  if (!event.dataTransfer.types.includes('Files')) return;
  event.preventDefault();
  $('dropzone').classList.remove('dragging');
  takeFiles([...event.dataTransfer.files]);
});

$('change-files').addEventListener('click', () => {
  files = [];
  state.report = null;
  $('results').hidden = true;
  $('review-form').hidden = false;
  setDesktopScreen('intake');
  showError();
  renderFiles();
  $('files').focus();
});

function setDesktopScreen(screen) {
  if (window.ledgerDesktop) window.ipc.postMessage(screen);
}

async function checkedFetch(url, options) {
  const response = await fetch(url, options);
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.message || `요청을 처리할 수 없습니다. (${response.status})`);
  }
  return response;
}

function withBusy(button, action) {
  return async () => {
    button.disabled = true;
    try { await action(); }
    catch (error) { notice(error.message); }
    finally { button.disabled = false; syncSelection(); }
  };
}

$('review-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  if (analyzing || files.length !== 2) return;
  const button = $('analyze-button');
  analyzing = true;
  button.textContent = '대조 중…';
  renderFiles();
  showError();
  try {
    const form = new FormData();
    for (const file of files) form.append('files', file, file.name);
    state.report = await (await checkedFetch('/api/review', { method: 'POST', body: form })).json();
    state.view = state.report.rows.some((row) => row.category !== 4) ? 'typed'
      : state.report.unassigned.length && !state.report.rows.length ? 'unassigned' : 'anomaly';
    state.anomalyView = 'all';
    $('search').value = '';
    $('account').value = '';
    $('category').value = '';
    $('review-form').hidden = true;
    $('results').hidden = false;
    showResults();
    setDesktopScreen('results');
    window.scrollTo(0, 0);
  } catch (error) {
    showError(error.message);
  } finally {
    analyzing = false;
    button.textContent = '시작';
    renderFiles();
  }
});

function node(tag, text, classname) {
  const el = document.createElement(tag);
  if (text !== undefined) el.textContent = text;
  if (classname) el.className = classname;
  return el;
}

function showResults() {
  const report = state.report;
  $('account').replaceChildren(new Option('모든 계정', ''),
    ...report.balances.map((balance) => new Option(balance.account, balance.account_code)));
  const unassignedTab = document.querySelector('[data-view="unassigned"]');
  unassignedTab.hidden = report.unassigned.length === 0;
  unassignedTab.querySelector('span').textContent = report.unassigned.length;
  $('unassigned-rows').replaceChildren(...report.unassigned.map((entry) => {
    const row = node('tr');
    row.append(node('td', entry.account), node('td', entry.date.slice(5)), node('td', entry.name || '—'),
      node('td', entry.memo), node('td', entry.debit ? formatMoney.format(entry.debit) : '', 'money'),
      node('td', entry.credit ? formatMoney.format(entry.credit) : '', 'money'),
      node('td', formatMoney.format(entry.balance), 'money'), node('td', `${entry.sheet} ${entry.row}행`));
    return row;
  }));
  $('review-meta').textContent = `${report.company} · ${report.end} 기준 · 잔액 0원 제외 ${report.zero}건`;
  $('coverage').replaceChildren(...report.coverage.map((line) => node('li', line)));
  $('coverage').hidden = !report.coverage.length;
  const counts = [0, 0, 0, 0];
  for (const row of report.rows) counts[row.category - 1]++;
  document.querySelector('[data-view="typed"] span').textContent = counts[0] + counts[1] + counts[2];
  document.querySelector('[data-view="anomaly"] span').textContent = counts[3];
  $('truncation-count').textContent = `${report.rows.reduce((count, row) => count + row.truncations.length, 0)}건`;
  drawRows();
}

function drawRows() {
  if (!state.report) return;
  for (const tab of document.querySelectorAll('[data-view]')) {
    tab.setAttribute('aria-pressed', String(tab.dataset.view === state.view));
  }
  const unassigned = state.view === 'unassigned';
  for (const button of document.querySelectorAll('[data-audit]')) {
    button.hidden = button.dataset.audit !== (unassigned ? 'anomaly' : state.view);
  }
  $('registered-panel').hidden = unassigned;
  $('unassigned-panel').hidden = !unassigned;
  if (unassigned) return;
  const anomaly = state.view === 'anomaly';
  const truncation = anomaly && state.anomalyView === 'truncation';
  $('category-filter').hidden = anomaly;
  $('anomaly-views').hidden = !anomaly;
  for (const tab of document.querySelectorAll('[data-anomaly]')) {
    tab.setAttribute('aria-pressed', String(tab.dataset.anomaly === state.anomalyView));
  }
  $('vendor-list').classList.toggle('truncation-list', truncation);
  $('posting-heading').textContent = truncation ? '발생액 및 원본' : '잔액 유형';
  $('payment-heading').textContent = truncation ? '지급액 및 원본' : '마감 잔액';
  $('reason-heading').textContent = truncation ? '차액' : '확인 사유';
  $('reason-heading').classList.toggle('money', truncation);
  const search = $('search').value.trim().toLowerCase();
  const account = $('account').value;
  const category = Number($('category').value);
  state.visible = state.report.rows.filter((row) => {
    const group = anomaly ? row.category === 4 : row.category !== 4;
    return group && (!account || row.account_code === account)
      && (anomaly || !category || row.category === category)
      && (!truncation || row.truncations.length)
      && (!search || `${row.name} ${row.vendor_code}`.toLowerCase().includes(search));
  });
  state.selected.clear();
  const rows = document.createDocumentFragment();
  for (const row of state.visible) {
    const tr = node('tr');
    const checkbox = node('input');
    checkbox.type = 'checkbox';
    checkbox.dataset.key = row.key;
    checkbox.setAttribute('aria-label', `${row.name} ${row.account} 선택`);
    checkbox.addEventListener('change', () => {
      if (checkbox.checked) state.selected.add(row.key);
      else state.selected.delete(row.key);
      syncSelection();
    });
    const select = node('td');
    select.append(checkbox);
    const vendor = node('td');
    const action = node('button', row.name, 'row-action');
    action.type = 'button';
    action.setAttribute('aria-label', `${row.name} 원장 열기`);
    action.addEventListener('click', () => showVendor(row));
    vendor.append(action, node('span', row.vendor_code, 'code'));
    const accountCell = node('td', row.account);
    tr.append(select, vendor, accountCell);
    rows.append(tr);
    if (truncation) {
      select.rowSpan = vendor.rowSpan = accountCell.rowSpan = row.truncations.length;
      for (const [index, entry] of row.truncations.entries()) {
        const line = index === 0 ? tr : node('tr');
        line.append(truncationCell(entry.accrued, entry.charges), truncationCell(entry.paid, [entry.payment]),
          node('td', `${formatMoney.format(entry.difference)}원`, 'money'));
        if (index) rows.append(line);
      }
    } else {
      tr.append(node('td', categories[row.category - 1]),
        node('td', `${formatMoney.format(row.balance)}원`, 'money'), node('td', row.reason));
    }
  }
  $('vendors').replaceChildren(rows);
  $('empty').hidden = state.visible.length !== 0;
  $('empty').textContent = truncation ? '이 조건에 해당하는 절사 차액이 없습니다.' : '이 조건에 해당하는 거래처원장이 없습니다.';
  syncSelection();
}

function truncationCell(amount, sources) {
  const cell = node('td', `${formatMoney.format(amount)}원`, 'money');
  for (const source of sources) {
    const date = source.date || '초기이월';
    cell.append(node('span', `${date} · ${source.sheet} ${source.row}행`, 'posting-source'));
  }
  return cell;
}

for (const tab of document.querySelectorAll('[data-view]')) {
  tab.addEventListener('click', () => { state.view = tab.dataset.view; drawRows(); });
}
for (const tab of document.querySelectorAll('[data-anomaly]')) {
  tab.addEventListener('click', () => { state.anomalyView = tab.dataset.anomaly; drawRows(); });
}
$('search').addEventListener('input', drawRows);
$('account').addEventListener('change', drawRows);
$('category').addEventListener('change', drawRows);

function syncSelection() {
  const count = state.selected.size;
  const total = state.visible.length;
  $('selection-label').textContent = count ? `선택 원장 ${count}건` : `현재 목록 전체 원장 ${total}건`;
  $('select-all').disabled = total === 0;
  $('select-all').checked = count > 0 && count === total;
  $('select-all').indeterminate = count > 0 && count < total;
  for (const id of ['batch-print', 'batch-excel']) {
    if (!$(id).dataset.busy) $(id).disabled = total === 0;
  }
}

$('select-all').addEventListener('change', () => {
  const checked = $('select-all').checked;
  state.selected.clear();
  for (const input of $('vendors').querySelectorAll('input[type="checkbox"]')) {
    input.checked = checked;
    if (checked) state.selected.add(input.dataset.key);
  }
  syncSelection();
});

function chosenKeys() {
  return state.selected.size ? [...state.selected] : state.visible.map((row) => row.key);
}

function showLedger(ledger) {
  for (const account of $('vendor-accounts').children) {
    account.setAttribute('aria-pressed', String(account.dataset.key === ledger.key));
  }
  $('ledger-lines').replaceChildren(...ledger.lines.map((line) => {
    const tr = node('tr', undefined, line.kind);
    const label = line.kind === 'month' ? '월계' : line.kind === 'cumulative' ? '누계' : line.memo;
    tr.append(
      node('td', line.date?.slice(5) || ''),
      node('td', label),
      node('td', line.debit ? formatMoney.format(line.debit) : '', 'money'),
      node('td', line.credit ? formatMoney.format(line.credit) : '', 'money'),
      node('td', line.balance == null ? '' : formatMoney.format(line.balance), 'money'),
    );
    return tr;
  }));
  $('ledger-message').hidden = true;
  $('ledger-table').hidden = false;
  $('ledger-view').scrollTop = 0;
}

async function showVendor(row) {
  const report = state.report;
  state.vendorRows = report.rows.filter((record) => record.vendor_code === row.vendor_code);
  $('vendor-title').textContent = row.name;
  $('vendor-code').textContent = `${row.vendor_code} · ${report.start} ~ ${report.end}`;
  $('vendor-accounts').replaceChildren();
  $('ledger-table').hidden = true;
  $('ledger-message').textContent = '원장 불러오는 중…';
  $('ledger-message').hidden = false;
  $('ledger-view').setAttribute('aria-busy', 'true');
  $('vendor-dialog').showModal();

  ledgerRequest?.abort();
  const request = new AbortController();
  ledgerRequest = request;
  try {
    const keys = state.vendorRows.map((record) => record.key);
    const response = await checkedFetch(`/api/review/${report.id}/detail`, {
      ...selectionOptions(keys), signal: request.signal,
    });
    const ledgers = await response.json();
    if (request.signal.aborted) return;
    $('vendor-accounts').replaceChildren(...ledgers.map((ledger) => {
      const account = node('button', ledger.account, 'ledger-account');
      account.type = 'button';
      account.dataset.key = ledger.key;
      account.addEventListener('click', () => showLedger(ledger));
      return account;
    }));
    showLedger(ledgers.find((ledger) => ledger.key === row.key) || ledgers[0]);
  } catch (error) {
    if (!request.signal.aborted) $('ledger-message').textContent = error.message;
  } finally {
    if (ledgerRequest === request) $('ledger-view').setAttribute('aria-busy', 'false');
  }
}

$('vendor-dialog').addEventListener('close', () => ledgerRequest?.abort());

function selectionOptions(keys) {
  return { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ keys }) };
}

const desktopRequests = new Map();
let desktopRequestId = 0;
window.ledgerDesktopResult = ({ request_id, error, saved }) => {
  const pending = desktopRequests.get(request_id);
  if (!pending) return;
  desktopRequests.delete(request_id);
  if (error) pending.reject(new Error(error));
  else pending.resolve(saved);
};

function desktopCommand(command, fields) {
  const request_id = ++desktopRequestId;
  return new Promise((resolve, reject) => {
    desktopRequests.set(request_id, { resolve, reject });
    try {
      window.ipc.postMessage(JSON.stringify({ command, id: state.report.id, request_id, ...fields }));
    } catch (error) {
      desktopRequests.delete(request_id);
      reject(error);
    }
  });
}

async function saveInDesktop(command, fields) {
  if (await desktopCommand(command, fields)) notice('엑셀 파일을 저장했습니다.');
}

async function saveWorkbook(url, options) {
  const response = await checkedFetch(url, options);
  const header = response.headers.get('Content-Disposition') || '';
  const name = header.match(/filename\*=UTF-8''([^;]+)/)?.[1];
  const blob = URL.createObjectURL(await response.blob());
  const link = node('a');
  link.href = blob;
  link.download = name ? decodeURIComponent(name) : '거래처원장.xlsx';
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(blob), 15000);
}

async function printLedgers(keys) {
  if (!keys.length) return;
  if (window.ledgerDesktop) {
    await desktopCommand('print', { keys });
    return;
  }
  const popup = window.open('', '_blank');
  if (!popup) throw new Error('인쇄 창을 열 수 없습니다. 브라우저에서 팝업을 허용하세요.');
  popup.document.title = '거래처원장 인쇄';
  popup.document.body.textContent = '인쇄 준비 중…';
  try {
    const response = await checkedFetch(`/api/review/${state.report.id}/print`, selectionOptions(keys));
    const html = await response.text();
    if (popup.closed) return;
    popup.document.open();
    popup.document.write(html);
    popup.document.close();
    popup.document.getElementById('print-button').addEventListener('click', () => popup.print());
    await popup.document.fonts.ready;
    if (!popup.closed) {
      popup.focus();
      popup.print();
    }
  } catch (error) {
    popup.close();
    throw error;
  }
}

for (const button of document.querySelectorAll('[data-audit]')) {
  button.addEventListener('click', withBusy(button, () => {
    const group = button.dataset.audit;
    return window.ledgerDesktop
      ? saveInDesktop('save_audit', { group })
      : saveWorkbook(`/api/review/${state.report.id}/workbook/${group}`);
  }));
}

function act(buttonId, action) {
  const button = $(buttonId);
  button.addEventListener('click', withBusy(button, async () => {
    button.dataset.busy = 'true';
    try { await action(); }
    finally { delete button.dataset.busy; }
  }));
}
const saveChosen = (keys) => window.ledgerDesktop
  ? saveInDesktop('save_ledgers', { keys })
  : saveWorkbook(`/api/review/${state.report.id}/ledgers`, selectionOptions(keys));
act('batch-print', () => printLedgers(chosenKeys()));
act('batch-excel', () => saveChosen(chosenKeys()));
act('vendor-print', () => printLedgers(state.vendorRows.map((row) => row.key)));
act('vendor-excel', () => saveChosen(state.vendorRows.map((row) => row.key)));
