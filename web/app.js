'use strict';

const $ = (id) => document.getElementById(id);
const categories = ['마감월 발생분', '두 달 뒤 정산', '기초이월 그대로', '이상거래'];
const steps = { monthly: 1, quarterly: 3, half_yearly: 6, annually: 12 };
const formatMoney = new Intl.NumberFormat('ko-KR');
const state = { report: null, view: 'typed', visible: [], selected: new Set(), vendorRows: [] };
let notificationTimer;

function notice(message) {
  const el = $('notification');
  el.textContent = message;
  el.hidden = false;
  clearTimeout(notificationTimer);
  notificationTimer = setTimeout(() => { el.hidden = true; }, 5700);
}

function setPeriod() {
  const year = Number($('year').value);
  const month = Number($('month').value);
  if (year < 1900 || year > 9998 || !month) {
    $('period-label').textContent = '검토 연도와 마감월을 선택하세요.';
    return;
  }
  const last = new Date(year, month, 0).getDate();
  $('period-label').textContent = `누적 기간  ${year}.01.01 ~ ${year}.${String(month).padStart(2, '0')}.${last}`;
}

function updateMonths(wanted) {
  const monthSelect = $('month');
  const step = steps[$('cadence').value];
  const current = Number(wanted || monthSelect.value || 12);
  const month = Math.floor(current / step) * step || step;
  monthSelect.replaceChildren(...Array.from({ length: 12 / step }, (_, index) => {
    const value = (index + 1) * step;
    return new Option(`${value}월 마감`, String(value), false, value === month);
  }));
  setPeriod();
}

const now = new Date();
const latestClosedMonth = new Date(now.getFullYear(), now.getMonth(), 0);
$('year').value = latestClosedMonth.getFullYear();
updateMonths(latestClosedMonth.getMonth() + 1);
$('cadence').addEventListener('change', () => {
  const step = steps[$('cadence').value];
  if (Number($('year').value) === latestClosedMonth.getFullYear() && latestClosedMonth.getMonth() + 1 < step) {
    $('year').value = latestClosedMonth.getFullYear() - 1;
    updateMonths(12);
  } else {
    updateMonths();
  }
});
$('year').addEventListener('input', setPeriod);
$('month').addEventListener('change', setPeriod);

for (const id of ['ledger', 'openings']) {
  $(id).addEventListener('change', () => {
    const name = $(id).files[0]?.name || '엑셀 파일 선택';
    const caption = $(`${id}-file`);
    caption.textContent = name;
    caption.title = name;
  });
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
  const button = $('analyze-button');
  const caption = button.innerHTML;
  button.disabled = true;
  button.textContent = '원장 대조 중…';
  $('review-error').hidden = true;
  try {
    const form = new FormData(event.currentTarget);
    form.set('period', `${$('year').value}-${$('month').value.padStart(2, '0')}`);
    state.report = await (await checkedFetch('/api/review', { method: 'POST', body: form })).json();
    state.view = 'typed';
    $('search').value = '';
    $('account').value = '';
    $('category').value = '';
    $('results').hidden = false;
    showResults();
    $('results').scrollIntoView({ behavior: 'smooth', block: 'start' });
  } catch (error) {
    $('review-error').textContent = error.message;
    $('review-error').hidden = false;
  } finally {
    button.innerHTML = caption;
    button.disabled = false;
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
  $('review-meta').textContent = `${report.company} · ${report.start} ~ ${report.end} · 잔액 0원 제외 ${report.zero}건`;
  $('coverage').replaceChildren(...report.coverage.map((line) => node('li', line)));
  $('coverage').hidden = !report.coverage.length;
  const counts = [0, 0, 0, 0];
  for (const row of report.rows) counts[row.category - 1]++;
  $('metrics').replaceChildren(...categories.map((label, i) => {
    const box = node('div', undefined, 'metric');
    box.append(node('span', label), node('strong', String(counts[i])));
    return box;
  }));
  document.querySelector('[data-view="typed"] span').textContent = counts[0] + counts[1] + counts[2];
  document.querySelector('[data-view="anomaly"] span').textContent = counts[3];
  drawRows();
}

function drawRows() {
  if (!state.report) return;
  for (const tab of document.querySelectorAll('[data-view]')) {
    tab.setAttribute('aria-pressed', String(tab.dataset.view === state.view));
  }
  $('category-filter').hidden = state.view === 'anomaly';
  const search = $('search').value.trim().toLowerCase();
  const account = $('account').value;
  const category = Number($('category').value);
  state.visible = state.report.rows.filter((row) => {
    const group = state.view === 'anomaly' ? row.category === 4 : row.category !== 4;
    return group && (!account || row.account_code === account)
      && (state.view === 'anomaly' || !category || row.category === category)
      && (!search || `${row.name} ${row.vendor_code}`.toLowerCase().includes(search));
  });
  state.selected.clear();
  $('vendors').replaceChildren(...state.visible.map((row) => {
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
    vendor.append(node('strong', row.name), node('span', row.vendor_code, 'code'));
    const action = node('button', '거래처 출력', 'row-action');
    action.type = 'button';
    action.addEventListener('click', () => showVendor(row));
    const tdAction = node('td');
    tdAction.append(action);
    tr.append(select, vendor, node('td', row.account), node('td', categories[row.category - 1]),
      node('td', `${formatMoney.format(row.balance)}원`, 'money'), node('td', row.reason), tdAction);
    return tr;
  }));
  $('empty').hidden = state.visible.length !== 0;
  syncSelection();
}

for (const tab of document.querySelectorAll('[data-view]')) {
  tab.addEventListener('click', () => { state.view = tab.dataset.view; drawRows(); });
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

function showVendor(row) {
  state.vendorRows = state.report.rows.filter((record) => record.vendor_code === row.vendor_code);
  $('vendor-title').textContent = row.name;
  $('vendor-code').textContent = `거래처 코드 ${row.vendor_code} · 전달할 원장 ${state.vendorRows.length}건`;
  $('vendor-accounts').replaceChildren(...state.vendorRows.map((record) => {
    const li = node('li');
    li.append(node('span', record.account), node('strong', `${formatMoney.format(record.balance)}원`));
    return li;
  }));
  $('vendor-dialog').showModal();
}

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
