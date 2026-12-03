use crate::model::*;
use anyhow::{Context, Result, bail, ensure};
use calamine::{Data, DataType, Reader, open_workbook_auto_from_rs};
use chrono::{Datelike, NaiveDate};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

type Balances = BTreeMap<Account, i64>;

fn raw_book(bytes: Vec<u8>, label: &str) -> Result<RawBook> {
    let mut book = open_workbook_auto_from_rs(Cursor::new(bytes))
        .with_context(|| format!("{label} 엑셀을 열 수 없습니다."))?;
    book.sheet_names()
        .into_iter()
        .map(|name| {
            let range = book
                .worksheet_range(&name)
                .with_context(|| format!("{label}의 {name} 탭을 읽을 수 없습니다."))?;
            let (row, col) = range.start().unwrap_or((0, 0));
            Ok(RawSheet {
                name,
                row_offset: row as usize,
                col_offset: col as usize,
                rows: range.rows().map(|row| row.to_vec()).collect(),
            })
        })
        .collect()
}

fn compact(value: &str) -> String {
    value.chars().filter(|c| !c.is_whitespace()).collect()
}

pub fn cell_text(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        _ => cell.to_string(),
    }
}

fn label_value(raw: &str) -> Option<(&str, &str)> {
    raw.split_once([':', '：'])
        .map(|(key, val)| (key.trim(), val.trim()))
}

fn company(book: &RawBook) -> Option<String> {
    book.iter()
        .flat_map(|sheet| sheet.rows.iter().take(12))
        .flatten()
        .find_map(|c| {
            let (key, value) = label_value(c.get_string()?)?;
            (compact(key) == "회사명" && !value.is_empty()).then(|| value.to_owned())
        })
}

fn opening_year(book: &RawBook) -> Option<i32> {
    book.iter()
        .flat_map(|sheet| sheet.rows.iter().take(12))
        .flatten()
        .find_map(|c| {
            let (key, value) = label_value(c.get_string()?)?;
            matches!(compact(key).as_str(), "년도" | "연도")
                .then(|| value.trim_end_matches('년').trim().parse().ok())
                .flatten()
        })
}

fn full_date(s: &str) -> Option<NaiveDate> {
    ["%Y-%m-%d", "%Y.%m.%d", "%Y/%m/%d", "%Y%m%d"]
        .iter()
        .find_map(|format| NaiveDate::parse_from_str(s.trim(), format).ok())
}

fn declared_period(book: &RawBook) -> Option<(NaiveDate, NaiveDate)> {
    book.iter()
        .flat_map(|sheet| sheet.rows.iter().take(12))
        .flatten()
        .find_map(|c| {
            let (start, end) = c.get_string()?.split_once(['~', '～'])?;
            Some((full_date(start)?, full_date(end)?))
        })
}

fn date(cell: &Data, year: i32) -> Option<NaiveDate> {
    if let Some(s) = cell.get_string() {
        return full_date(s).or_else(|| {
            let (month, day) = s.trim().split_once(['-', '/', '.'])?;
            NaiveDate::from_ymd_opt(year, month.trim().parse().ok()?, day.trim().parse().ok()?)
        });
    }
    cell.as_date()
}

const EXCEL_INTEGER: i64 = 9_007_199_254_740_991;

fn won(cell: &Data) -> Result<i64> {
    let value = match cell {
        Data::Empty => Some(0),
        Data::Int(n) => Some(*n),
        Data::Float(f) if f.fract() == 0.0 && f.abs() <= EXCEL_INTEGER as f64 => Some(*f as i64),
        Data::String(s) if s.trim().is_empty() => Some(0),
        Data::String(s) => {
            let s = s.trim().replace([',', ' '], "");
            if let Some(s) = s.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
                s.parse::<i64>().ok().and_then(i64::checked_neg)
            } else {
                s.parse().ok()
            }
        }
        _ => None,
    };
    value
        .filter(|n| n.unsigned_abs() <= EXCEL_INTEGER as u64)
        .with_context(|| format!("정수 원화 금액을 읽을 수 없습니다 ({cell})."))
}

fn count_money(total: &mut u64, values: &[i64]) -> Result<()> {
    for value in values {
        *total += value.unsigned_abs();
        ensure!(
            *total <= EXCEL_INTEGER as u64,
            "원장 금액이 엑셀에서 정확히 표시할 수 있는 범위를 초과했습니다."
        );
    }
    Ok(())
}

fn account_code(raw: &str) -> String {
    let raw = compact(raw);
    // The opening balance export appends "00" to the three-digit ledger code.
    if raw.len() == 5 && raw.bytes().all(|c| c.is_ascii_digit()) && raw.ends_with("00") {
        raw[..3].to_owned()
    } else {
        raw
    }
}

#[derive(Clone, Debug)]
struct AccountLabel {
    code: String,
    name: String,
}

impl AccountLabel {
    fn key(&self) -> &str {
        if self.code.is_empty() {
            &self.name
        } else {
            &self.code
        }
    }

    fn heading(raw: &str) -> Self {
        let (code, name) = raw
            .trim_start()
            .strip_prefix('[')
            .and_then(|s| s.split_once(']'))
            .unwrap_or(("", raw));
        Self {
            code: account_code(code),
            name: compact(name),
        }
    }

    fn account(&self, side: BalanceSide) -> Account {
        Account {
            code: self.code.clone(),
            name: if self.name.is_empty() {
                self.code.clone()
            } else {
                self.name.clone()
            },
            side,
        }
    }
}

fn vendor_code(c: &Data) -> String {
    let text = cell_text(c);
    let text = text.trim();
    if !text.is_empty() && text.bytes().all(|ch| ch.is_ascii_digit()) && text.len() < 6 {
        format!("{text:0>6}")
    } else {
        text.to_owned()
    }
}

type OpeningColumns = (usize, usize, usize, usize, usize);

fn opening_columns(row: &[Data]) -> Option<OpeningColumns> {
    let labels: Vec<_> = row.iter().map(|c| compact(&cell_text(c))).collect();
    let name = labels
        .iter()
        .position(|s| s == "거래처명" || s == "거래처")?;
    let label = labels.iter().position(|s| s == "계정과목")?;
    let amount = labels.iter().position(|s| s == "금액" || s == "이월금액")?;
    let mut codes = labels
        .iter()
        .enumerate()
        .filter_map(|(i, s)| (s == "코드" || s.ends_with("코드")).then_some(i));
    Some((codes.next()?, name, codes.next()?, label, amount))
}

struct OpeningVendor {
    name: String,
    amount: i64,
    source: Location,
}

struct OpeningAccount {
    label: AccountLabel,
    vendors: BTreeMap<String, OpeningVendor>,
    total: i64,
}

type OpeningAccounts = BTreeMap<String, OpeningAccount>;

fn opening_balance(book: &RawBook, magnitude: &mut u64) -> Result<OpeningAccounts> {
    let mut accounts = OpeningAccounts::new();
    let mut found = false;
    for (sheet_index, sheet) in book.iter().enumerate() {
        let mut columns = None;
        for (index, row) in sheet.rows.iter().enumerate() {
            if let Some(found_columns) = opening_columns(row) {
                columns = Some(found_columns);
                found = true;
                continue;
            }
            let Some((code_col, name_col, account_col, label_col, amount_col)) = columns else {
                continue;
            };
            let label = AccountLabel {
                name: compact(&cell_text(&row[label_col])),
                code: account_code(&cell_text(&row[account_col])),
            };
            let code = vendor_code(&row[code_col]);
            let name = cell_text(&row[name_col]);
            if label.code.is_empty()
                && code.is_empty()
                && matches!(
                    label.name.trim_matches(['[', ']']),
                    "" | "합계" | "소계" | "누계"
                )
            {
                continue;
            }
            let row_num = index + sheet.row_offset + 1;
            ensure!(
                !label.key().is_empty(),
                "초기이월 {row_num}행의 계정과목을 확인하세요."
            );
            ensure!(
                !code.is_empty(),
                "초기이월 {row_num}행의 거래처 코드를 확인하세요."
            );
            let amount = won(&row[amount_col]).with_context(|| format!("초기이월 {row_num}행"))?;
            count_money(magnitude, &[amount])?;
            let group = accounts
                .entry(label.key().to_owned())
                .or_insert_with(|| OpeningAccount {
                    label,
                    vendors: BTreeMap::new(),
                    total: 0,
                });
            let entry = OpeningVendor {
                name: name.trim().to_owned(),
                amount,
                source: Location {
                    sheet: sheet_index,
                    row: row_num,
                },
            };
            ensure!(
                group.vendors.insert(code, entry).is_none(),
                "초기이월 {row_num}행에 동일 계정·거래처가 중복됩니다."
            );
            group.total += amount;
        }
    }
    ensure!(found, "거래처별 초기이월의 열 제목을 찾을 수 없습니다.");
    Ok(accounts)
}

#[derive(Clone, Copy)]
struct Columns {
    date: usize,
    memo: usize,
    code: usize,
    name: usize,
    debit: usize,
    credit: usize,
    balance: usize,
}

impl Columns {
    fn from_header(row: &[Data]) -> Option<Self> {
        let labels: Vec<_> = row.iter().map(|c| compact(&cell_text(c))).collect();
        let find = |options: &[&str]| labels.iter().position(|s| options.contains(&s.as_str()));
        Some(Self {
            date: find(&["날짜", "일자"])?,
            memo: find(&["적요란", "적요"])?,
            code: find(&["코드", "거래처코드"])?,
            name: find(&["거래처", "거래처명"])?,
            debit: find(&["차변"])?,
            credit: find(&["대변"])?,
            balance: find(&["잔액"])?,
        })
    }
}

struct Posted {
    transaction: Transaction,
    code: String,
    name: String,
    reported: i64,
}

struct Carry {
    debit: i64,
    credit: i64,
    balance: i64,
}

struct Section {
    label: Option<AccountLabel>,
    start: Location,
    carry: Option<Carry>,
    transactions: Vec<Posted>,
}

impl Section {
    fn opening(&self) -> i64 {
        self.carry.as_ref().map_or(0, |carry| carry.balance)
    }
}

fn location(book: &RawBook, source: Location) -> String {
    format!("원장 {} {}행", book[source.sheet].name, source.row)
}

fn scan_sections(book: &RawBook, year: i32, magnitude: &mut u64) -> Result<Vec<Section>> {
    let mut sections = Vec::new();
    for (sheet_index, sheet) in book.iter().enumerate() {
        let mut columns = None;
        let mut heading = None::<AccountLabel>;
        let mut active = None::<Section>;
        for (index, row) in sheet.rows.iter().enumerate() {
            let source = Location {
                sheet: sheet_index,
                row: index + sheet.row_offset + 1,
            };
            let at = || location(book, source);
            if let Some(title) = row.iter().find_map(|c| {
                let (key, value) = label_value(c.get_string()?)?;
                (compact(key) == "계정과목").then_some(value)
            }) {
                let label = AccountLabel::heading(title);
                ensure!(
                    !label.key().is_empty(),
                    "{}: 계정과목 제목을 읽을 수 없습니다.",
                    at()
                );
                if active
                    .as_ref()
                    .and_then(|section| section.label.as_ref())
                    .is_some_and(|current| current.key() == label.key())
                {
                    continue;
                }
                sections.extend(active.take());
                heading = Some(label);
                continue;
            }
            if let Some(header) = Columns::from_header(row) {
                columns = Some(header);
                continue;
            }
            let Some(cols) = columns else { continue };
            let memo = cell_text(&row[cols.memo]);
            let date_cell = &row[cols.date];
            let money = |column| won(&row[column]).with_context(at);
            if cell_text(date_cell).trim().is_empty() {
                if compact(&memo) == "전기이월" {
                    sections.extend(active.take());
                    active = Some(Section {
                        label: heading.take(),
                        start: source,
                        carry: Some(Carry {
                            debit: money(cols.debit)?,
                            credit: money(cols.credit)?,
                            balance: money(cols.balance)?,
                        }),
                        transactions: vec![],
                    });
                }
                continue;
            }
            let section = active.get_or_insert_with(|| Section {
                label: heading.take(),
                start: source,
                carry: None,
                transactions: vec![],
            });
            let day = date(date_cell, year)
                .with_context(|| format!("{}: 거래일을 읽을 수 없습니다.", at()))?;
            ensure!(
                section
                    .transactions
                    .last()
                    .is_none_or(|previous| previous.transaction.date <= day),
                "{}: 원장 날짜가 역순입니다.",
                at()
            );
            let debit = money(cols.debit)?;
            let credit = money(cols.credit)?;
            count_money(magnitude, &[debit, credit])?;
            section.transactions.push(Posted {
                transaction: Transaction {
                    date: day,
                    memo,
                    debit,
                    credit,
                    source,
                },
                code: vendor_code(&row[cols.code]),
                name: cell_text(&row[cols.name]).trim().to_owned(),
                reported: money(cols.balance)?,
            });
        }
        sections.extend(active);
    }
    ensure!(
        !sections.is_empty(),
        "계정별 원장의 열 제목과 계정 구간을 찾을 수 없습니다."
    );
    Ok(sections)
}

fn match_label(label: &AccountLabel, openings: &OpeningAccounts) -> Result<AccountLabel> {
    if let Some(opening) = openings.get(label.key())
        && label.name.is_empty()
    {
        return Ok(opening.label.clone());
    }
    if label.code.is_empty() && !openings.contains_key(label.key()) {
        let mut candidates = openings
            .values()
            .filter(|entry| entry.label.name == label.name);
        if let Some(found) = candidates.next() {
            ensure!(
                candidates.next().is_none(),
                "계정과목 {}에 코드가 여러 개 있습니다. 원장에 계정 코드를 표시하세요.",
                label.name
            );
            return Ok(found.label.clone());
        }
    }
    Ok(label.clone())
}

fn section_labels(
    sections: &[Section],
    openings: &OpeningAccounts,
    book: &RawBook,
) -> Result<Vec<AccountLabel>> {
    let mut used = BTreeSet::new();
    let mut labels: Vec<_> = sections
        .iter()
        .map(|section| {
            section
                .label
                .as_ref()
                .map(|label| match_label(label, openings))
                .transpose()
        })
        .collect::<Result<_>>()?;
    for (section, label) in sections.iter().zip(&labels) {
        if let Some(label) = label {
            ensure!(
                used.insert(label.key().to_owned()),
                "{}: 계정과목 {}의 원장 구간이 중복됩니다.",
                location(book, section.start),
                label.key()
            );
        }
    }
    for (section, label) in sections.iter().zip(&mut labels) {
        if label.is_some() {
            continue;
        }
        let mut candidates = openings
            .values()
            .filter(|entry| !used.contains(entry.label.key()) && entry.total == section.opening());
        let first = candidates.next();
        let second = candidates.next();
        let Some(found) = first.filter(|_| second.is_none()) else {
            bail!(
                "{}: 계정명이 없는 구간을 초기이월 합계 {}원으로 특정할 수 없습니다. 계정과목이 표시된 원장을 넣으세요.",
                location(book, section.start),
                section.opening()
            );
        };
        used.insert(found.label.key().to_owned());
        *label = Some(found.label.clone());
    }
    Ok(labels.into_iter().map(Option::unwrap).collect())
}

fn balance_side(section: &Section, book: &RawBook) -> Result<BalanceSide> {
    let mut candidates = [BalanceSide::Debit, BalanceSide::Credit].to_vec();
    let mut running = section.opening();
    if let Some(carry) = &section.carry
        && (carry.debit != 0 || carry.credit != 0)
    {
        candidates.retain(|side| side.change(carry.debit, carry.credit) == carry.balance);
        ensure!(
            !candidates.is_empty(),
            "{}: 전기이월의 차변·대변과 잔액이 일치하지 않습니다.",
            location(book, section.start)
        );
    }
    for post in &section.transactions {
        let tx = &post.transaction;
        candidates.retain(|side| running + side.change(tx.debit, tx.credit) == post.reported);
        ensure!(
            !candidates.is_empty(),
            "{}: 차변·대변을 반영한 누적 잔액이 원장 잔액과 다릅니다.",
            location(book, tx.source)
        );
        running = post.reported;
    }
    match candidates.as_slice() {
        [side] => Ok(*side),
        [_, _] if section.opening() == 0 => Ok(BalanceSide::Debit),
        _ => bail!(
            "{}: 기초이월의 차변·대변 방향을 원장에서 확인할 수 없습니다.",
            location(book, section.start)
        ),
    }
}

struct LedgerReading {
    vendors: Vec<Vendor>,
    unassigned: Vec<Unassigned>,
    balances: Balances,
    latest: Option<NaiveDate>,
    ignored_after: usize,
    missing_accounts: Vec<String>,
}

fn read_ledger(
    book: &RawBook,
    period: &Period,
    mut openings: OpeningAccounts,
    magnitude: &mut u64,
) -> Result<LedgerReading> {
    let sections = scan_sections(book, period.start.year(), magnitude)?;
    let labels = section_labels(&sections, &openings, book)?;
    let mut balances = Balances::new();
    let mut all_vendors = Vec::new();
    let mut unassigned = Vec::new();
    let mut latest = None::<NaiveDate>;
    let mut ignored_after = 0;

    for (section, label) in sections.into_iter().zip(labels) {
        let opening = openings.remove(label.key());
        let carry = section.opening();
        ensure!(
            opening.as_ref().map_or(0, |record| record.total) == carry,
            "{}: {}의 초기이월 합계와 원장 전기이월이 다릅니다.",
            location(book, section.start),
            label.key()
        );
        let account = label.account(balance_side(&section, book)?);
        let mut vendors = BTreeMap::new();
        if let Some(opening) = opening {
            for (code, entry) in opening.vendors {
                vendors.insert(
                    code.clone(),
                    Vendor {
                        account: account.clone(),
                        code,
                        name: entry.name,
                        opening: entry.amount,
                        opening_source: Some(entry.source),
                        transactions: vec![],
                    },
                );
            }
        }
        let mut balance = carry;
        let mut unassigned_total = 0;
        for post in section.transactions {
            let tx = post.transaction;
            ensure!(
                tx.date >= period.start,
                "{}: 검토 연도 이전 거래가 있습니다.",
                location(book, tx.source)
            );
            latest = latest.max(Some(tx.date));
            if tx.date > period.end {
                ignored_after += 1;
                continue;
            }
            balance = post.reported;
            if post.code.is_empty() {
                unassigned_total += account.change(tx.debit, tx.credit);
                unassigned.push(Unassigned {
                    account: account.clone(),
                    transaction: tx,
                    name: post.name,
                    balance,
                });
                continue;
            }
            let vendor = vendors.entry(post.code.clone()).or_insert_with(|| Vendor {
                account: account.clone(),
                code: post.code,
                name: String::new(),
                opening: 0,
                opening_source: None,
                transactions: vec![],
            });
            if vendor.name.is_empty() {
                vendor.name = post.name;
            }
            vendor.transactions.push(tx);
        }
        for vendor in vendors.values_mut().filter(|v| v.name.is_empty()) {
            vendor.name = "거래처명 없음".into();
        }
        let calculated: i64 = vendors
            .values()
            .map(|v| {
                v.opening
                    + v.transactions
                        .iter()
                        .map(|t| account.change(t.debit, t.credit))
                        .sum::<i64>()
            })
            .sum();
        ensure!(
            calculated + unassigned_total == balance,
            "{} 거래처 잔액과 코드 없는 증감 합계가 계정 원장과 다릅니다.",
            account.name()
        );
        balances.insert(account, balance);
        all_vendors.extend(vendors.into_values());
    }

    let missing_accounts = openings
        .into_values()
        .filter(|account| account.vendors.values().any(|v| v.amount != 0))
        .map(|account| {
            if account.label.name.is_empty() {
                account.label.code
            } else {
                account.label.name
            }
        })
        .collect();
    Ok(LedgerReading {
        vendors: all_vendors,
        unassigned,
        balances,
        latest,
        ignored_after,
        missing_accounts,
    })
}

#[derive(Clone, Copy)]
enum FileRole {
    Ledger,
    Openings,
}

fn file_role(book: &RawBook) -> Option<FileRole> {
    let (mut ledger, mut openings) = (false, false);
    for row in book.iter().flat_map(|sheet| &sheet.rows) {
        ledger |= Columns::from_header(row).is_some();
        openings |= opening_columns(row).is_some();
    }
    match (ledger, openings) {
        (true, false) => Some(FileRole::Ledger),
        (false, true) => Some(FileRole::Openings),
        _ => None,
    }
}

fn infer_period(ledger: &RawBook, openings: &RawBook) -> Result<Period> {
    let declared = declared_period(ledger);
    let year = opening_year(openings)
        .or_else(|| declared.map(|(start, _)| start.year()))
        .context("초기이월과 원장에서 검토 연도를 읽을 수 없습니다.")?;
    let annual_end = NaiveDate::from_ymd_opt(year, 12, 31).context("검토 연도를 확인하세요.")?;

    // A shorter report explicitly selects a cutoff, including months with no activity.
    // A full-year report can be exported midyear, so its latest dated entry supplies the month.
    let declared_end = declared
        .map(|(_, end)| end)
        .filter(|end| end.year() == year);
    let exact_period = declared_end.filter(|&end| end < annual_end);
    let basis = if let Some(end) = exact_period {
        end
    } else {
        let mut latest = None;
        for sheet in ledger {
            let mut columns = None;
            for row in &sheet.rows {
                if let Some(header) = Columns::from_header(row) {
                    columns = Some(header);
                } else if let Some(cols) = columns
                    && let Some(day) = date(&row[cols.date], year)
                    && day.year() == year
                {
                    latest = latest.max(Some(day));
                }
            }
        }
        latest
            .or(declared_end)
            .context("계정별 원장에서 마감월을 읽을 수 없습니다.")?
    };
    Period::parse(&basis.format("%Y-%m").to_string(), Cadence::Monthly)
}

pub fn parse(files: [Vec<u8>; 2], period: Option<Period>) -> Result<Input> {
    let [first, second] = files;
    let first = raw_book(first, "첫 번째")?;
    let second = raw_book(second, "두 번째")?;
    let (ledger, openings) = match (file_role(&first), file_role(&second)) {
        (Some(FileRole::Ledger), Some(FileRole::Openings)) => (first, second),
        (Some(FileRole::Openings), Some(FileRole::Ledger)) => (second, first),
        _ => bail!("거래처별 초기이월과 계정별 원장을 하나씩 넣으세요."),
    };
    let inferred = period.is_none();
    let period = match period {
        Some(period) => period,
        None => infer_period(&ledger, &openings)?,
    };
    let company_name = company(&ledger)
        .or_else(|| company(&openings))
        .context("회사명을 찾을 수 없습니다.")?;
    if let Some(other) = company(&openings) {
        ensure!(
            compact(&company_name) == compact(&other),
            "두 입력 파일의 회사명이 다릅니다."
        );
    }
    let declared = declared_period(&ledger);
    let year = period.start.year();
    if let Some(open_year) = opening_year(&openings) {
        ensure!(
            open_year == year,
            "초기이월 연도({open_year}년)와 검토 연도({year}년)가 다릅니다."
        );
    }
    if let Some((start, _)) = declared {
        ensure!(
            start.year() == year,
            "계정별 원장 시작 연도와 검토 연도가 다릅니다."
        );
    }

    let mut magnitude = 0;
    let opening_accounts = opening_balance(&openings, &mut magnitude)?;
    let reading = read_ledger(&ledger, &period, opening_accounts, &mut magnitude)?;
    let mut coverage = Vec::new();
    match declared {
        Some((start, end)) if start > period.start || end < period.end => {
            coverage.push(format!(
                "원장 조회기간 {start} ~ {end}이 누적 검토기간을 모두 포함하지 않습니다."
            ));
        }
        None => coverage
            .push("원장 조회기간 표시를 찾을 수 없어 마감 자료 범위를 확인해야 합니다.".into()),
        _ => {}
    }
    if !inferred && reading.latest.is_none_or(|latest| latest < period.end) {
        let date = reading
            .latest
            .map_or_else(|| "없음".into(), |d| d.to_string());
        coverage.push(format!(
            "원장 마지막 거래일은 {date}입니다. 선택한 기준일까지 자료가 확정됐는지 확인하세요."
        ));
    }
    if reading.ignored_after > 0 {
        coverage.push(format!(
            "기준일 이후 거래 {}건은 기말 잔액에서 제외했습니다.",
            reading.ignored_after
        ));
    }
    if !reading.missing_accounts.is_empty() {
        coverage.push(format!(
            "초기이월에만 있는 계정은 계정별 원장이 필요합니다. {}",
            reading.missing_accounts.join(", ")
        ));
    }
    Ok(Input {
        company: company_name,
        period,
        latest: reading.latest,
        coverage,
        vendors: reading.vendors,
        unassigned: reading.unassigned,
        account_balances: reading.balances,
        ledger,
        openings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_xlsxwriter::Workbook;

    #[test]
    fn reads_other_accounts_and_reports_transactions_without_a_vendor_code() -> Result<()> {
        let mut ledger = Workbook::new();
        let sheet = ledger.add_worksheet();
        sheet.write_string(0, 0, "2026.01.01 ~ 2026.11.30")?;
        sheet.write_string(1, 0, "회사명 : 대조업체")?;
        sheet.write_string(1, 6, "계정과목 : [112] 공사미수금")?;
        sheet.write_row(
            2,
            0,
            ["날짜", "적요", "코드", "거래처", "차변", "대변", "잔액"],
        )?;
        sheet.write_row(3, 0, ["11-01", "공사 대금", "000002", "공사업체"])?;
        sheet.write_number(3, 4, 150)?;
        sheet.write_number(3, 6, 150)?;
        sheet.write_string(5, 1, "전기이월")?;
        sheet.write_number(5, 5, 50)?;
        sheet.write_number(5, 6, 50)?;
        sheet.write_row(6, 0, ["02-01", "지급", "000001", "이월 거래처"])?;
        sheet.write_number(6, 4, 50)?;
        sheet.write_row(7, 0, ["11-04", "발생", "000002", "공사업체"])?;
        sheet.write_number(7, 5, 230)?;
        sheet.write_number(7, 6, 230)?;
        sheet.write_row(8, 0, ["11-15", "이월 거래처 지급"])?;
        sheet.write_number(8, 4, 70)?;
        sheet.write_number(8, 6, 160)?;

        let mut openings = Workbook::new();
        let sheet = openings.add_worksheet();
        sheet.write_string(0, 2, "년도 : 2026년")?;
        sheet.write_row(1, 0, ["코드", "거래처명", "코드", "계정과목", "금액"])?;
        sheet.write_row(2, 0, ["000001", "이월 거래처", "98700", "기타보증금"])?;
        sheet.write_number(2, 4, 50)?;

        let input = parse([ledger.save_to_buffer()?, openings.save_to_buffer()?], None)?;
        let accounts: Vec<_> = input
            .account_balances
            .iter()
            .map(|(account, balance)| (account.key(), account.name(), account.side, *balance))
            .collect();
        assert_eq!(
            accounts,
            [
                ("112", "공사미수금", BalanceSide::Debit, 150),
                ("987", "기타보증금", BalanceSide::Credit, 160),
            ]
        );
        let [unassigned] = input.unassigned.as_slice() else {
            panic!("expected one code-less posting");
        };
        assert_eq!(unassigned.account.key(), "987");
        assert_eq!(unassigned.transaction.source.row, 9);
        assert_eq!(unassigned.transaction.debit, 70);
        assert_eq!(unassigned.balance, 160);
        let report = crate::output::Report::from(input);
        let supplier = report
            .rows
            .iter()
            .find(|row| row.vendor.account.key() == "987")
            .unwrap();
        assert_eq!(supplier.balance, 230);
        Ok(())
    }

    #[test]
    fn year_to_date_keeps_opening_and_ignores_later_settlement() -> Result<()> {
        let mut ledger = Workbook::new();
        let sheet = ledger.add_worksheet();
        sheet.write_string(0, 0, "2026.01.01 ~ 2026.12.31")?;
        sheet.write_string(1, 0, "회사명 : 대조업체")?;
        sheet.write_string(1, 6, "계정과목 : [108] 외상매출금")?;
        sheet.write_row(
            2,
            0,
            ["날짜", "적요", "코드", "거래처", "차변", "대변", "잔액"],
        )?;
        sheet.write_string(3, 1, "전기이월")?;
        sheet.write_number(3, 4, 50)?;
        sheet.write_number(3, 6, 50)?;
        sheet.write_row(4, 0, ["02-01", "[품명] 판매", "000012", "대조상대"])?;
        sheet.write_number(4, 4, 90)?;
        sheet.write_number(4, 6, 140)?;
        sheet.write_row(5, 0, ["07-01", "수금", "000012", "대조상대"])?;
        sheet.write_number(5, 5, 140)?;
        sheet.write_number(5, 6, 0)?;

        let mut openings = Workbook::new();
        let sheet = openings.add_worksheet();
        sheet.write_string(0, 0, "회사명 : 대조업체")?;
        sheet.write_string(0, 2, "년도 : 2026년")?;
        sheet.write_row(1, 0, ["코드", "거래처명", "코드", "계정과목", "금액"])?;
        sheet.write_row(2, 0, ["000012", "대조상대", "10800", "외상매출금"])?;
        sheet.write_number(2, 4, 50)?;
        let ledger_bytes = ledger.save_to_buffer()?;
        let opening_bytes = openings.save_to_buffer()?;
        let automatic = parse([opening_bytes.clone(), ledger_bytes.clone()], None)?;
        assert_eq!(automatic.period.end.to_string(), "2026-07-31");
        assert_eq!(*automatic.account_balances.values().next().unwrap(), 0);
        let report = parse(
            [ledger_bytes, opening_bytes.clone()],
            Some(Period::parse("2026-06", Cadence::HalfYearly)?),
        )?;
        assert_eq!(*report.account_balances.values().next().unwrap(), 140);
        assert_eq!(report.vendors.len(), 1);
        assert_eq!(report.vendors[0].transactions.len(), 1);
        assert!(
            report
                .coverage
                .iter()
                .any(|message| message.contains("이후 거래 1건"))
        );
        let sheet = ledger.worksheet_from_index(0)?;
        sheet.write_string(0, 0, "2026.01.01 ~ 2026.06.30")?;
        let quarterly = parse([ledger.save_to_buffer()?, opening_bytes], None)?;
        assert_eq!(quarterly.period.end.to_string(), "2026-06-30");
        assert_eq!(*quarterly.account_balances.values().next().unwrap(), 140);
        Ok(())
    }
}
