use crate::model::*;
use anyhow::{Context, Result, bail, ensure};
use calamine::{Data, DataType, Reader, open_workbook_auto_from_rs};
use chrono::{Datelike, NaiveDate};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

type Vendors = BTreeMap<(Account, String), Vendor>;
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

fn account_name(raw: &str) -> Option<Account> {
    let name = compact(raw);
    Account::ALL.into_iter().find(|a| name == a.name())
}

fn account_code(raw: &str) -> Option<Account> {
    let raw = raw.trim();
    Account::ALL
        .into_iter()
        .find(|a| raw == a.code() || raw.strip_prefix(a.code()) == Some("00"))
}

fn account_from_heading(raw: &str) -> Option<Account> {
    if let Some((code, name)) = raw
        .trim_start()
        .strip_prefix('[')
        .and_then(|s| s.split_once(']'))
    {
        return account_name(name).or_else(|| account_code(code));
    }
    account_name(raw)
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

fn opening_balance(book: &RawBook, magnitude: &mut u64) -> Result<Vendors> {
    let mut vendors: Vendors = BTreeMap::new();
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
            let account_label = cell_text(&row[label_col]);
            let account = account_name(&account_label)
                .or_else(|| account_code(&cell_text(&row[account_col])));
            let Some(account) = account else { continue };
            let code = vendor_code(&row[code_col]);
            let name = cell_text(&row[name_col]);
            let row_num = index + sheet.row_offset + 1;
            ensure!(
                !code.is_empty() && !name.trim().is_empty(),
                "초기이월 {}행의 거래처 코드와 이름을 확인하세요.",
                row_num
            );
            let amount =
                won(&row[amount_col]).with_context(|| format!("초기이월 {}행", row_num))?;
            count_money(magnitude, &[amount])?;
            let v = Vendor {
                account,
                code: code.clone(),
                name: name.trim().to_owned(),
                opening: amount,
                opening_source: Some(Location {
                    sheet: sheet_index,
                    row: row_num,
                }),
                transactions: vec![],
            };
            ensure!(
                vendors.insert((account, code), v).is_none(),
                "초기이월 {}행에 동일 계정·거래처가 중복됩니다.",
                row_num
            );
        }
    }
    ensure!(found, "거래처별 초기이월의 열 제목을 찾을 수 없습니다.");
    Ok(vendors)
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

struct Section {
    account: Account,
    running: i64,
    last_day: Option<NaiveDate>,
}

struct LedgerReading {
    balances: Balances,
    latest: Option<NaiveDate>,
    ignored_after: usize,
    accounts_seen: BTreeSet<Account>,
}

fn read_ledger(
    book: &RawBook,
    period: &Period,
    input_year: i32,
    vendors: &mut Vendors,
    magnitude: &mut u64,
) -> Result<LedgerReading> {
    let opening: Balances = Account::ALL
        .into_iter()
        .map(|a| {
            (
                a,
                vendors
                    .values()
                    .filter(|v| v.account == a)
                    .map(|v| v.opening)
                    .sum(),
            )
        })
        .collect();
    let mut balances = opening.clone();
    let mut seen = BTreeSet::new();
    let mut latest: Option<NaiveDate> = None;
    let mut ignored_after = 0;
    let mut found_header = false;
    for (sheet_index, sheet) in book.iter().enumerate() {
        let mut cols = None;
        let mut pending = None;
        let mut unsupported = false;
        let mut current: Option<Section> = None;
        for (index, row) in sheet.rows.iter().enumerate() {
            let row_num = index + sheet.row_offset + 1;
            let where_at = || format!("원장 {} {}행", sheet.name, row_num);
            let heading = row.iter().find_map(|c| {
                let (key, value) = label_value(c.get_string()?)?;
                (compact(key) == "계정과목").then_some(value)
            });
            if let Some(heading) = heading {
                let account = account_from_heading(heading);
                unsupported = account.is_none();
                if current.as_ref().map(|s| s.account) != account {
                    current = None;
                    pending = account;
                }
            }
            if let Some(found) = Columns::from_header(row) {
                cols = Some(found);
                found_header = true;
                continue;
            }
            let Some(cols) = cols else { continue };
            if unsupported {
                continue;
            }

            let memo = cell_text(&row[cols.memo]);
            if compact(&memo) == "전기이월" && cell_text(&row[cols.date]).trim().is_empty() {
                let carry = won(&row[cols.balance]).with_context(where_at)?;
                let debit = won(&row[cols.debit]).with_context(where_at)?;
                let credit = won(&row[cols.credit]).with_context(where_at)?;
                let account = match pending.take() {
                    Some(a) => a,
                    None => {
                        let candidates: Vec<_> = Account::ALL
                            .into_iter()
                            .filter(|a| {
                                !seen.contains(a)
                                    && opening[a] == carry
                                    && a.change(debit, credit) == carry
                            })
                            .collect();
                        ensure!(
                            candidates.len() == 1,
                            "{}: 계정과목을 이월 합계로 특정할 수 없습니다.",
                            where_at()
                        );
                        candidates[0]
                    }
                };
                ensure!(
                    opening[&account] == carry,
                    "{}: {}의 초기이월 합계와 원장 전기이월이 다릅니다.",
                    where_at(),
                    account.name()
                );
                ensure!(
                    seen.insert(account),
                    "{}: {} 원장 구간이 중복됩니다.",
                    where_at(),
                    account.name()
                );
                current = Some(Section {
                    account,
                    running: carry,
                    last_day: None,
                });
                continue;
            }
            let date_cell = &row[cols.date];
            if cell_text(date_cell).trim().is_empty() {
                continue;
            }
            if heading.is_some() {
                continue;
            }
            let day = date(date_cell, input_year)
                .with_context(|| format!("{}: 거래일을 읽을 수 없습니다.", where_at()))?;
            let section = match current.as_mut() {
                Some(section) => section,
                None => {
                    let Some(account) = pending.take() else {
                        bail!("{}: 거래가 속한 계정과목을 찾을 수 없습니다.", where_at());
                    };
                    ensure!(
                        opening[&account] == 0,
                        "{}: 계정의 전기이월 행을 확인하세요.",
                        where_at()
                    );
                    ensure!(
                        seen.insert(account),
                        "{}: 계정과목 원장 구간이 중복됩니다.",
                        where_at()
                    );
                    current.insert(Section {
                        account,
                        running: 0,
                        last_day: None,
                    })
                }
            };
            ensure!(
                day >= period.start,
                "{}: 검토 연도 이전 거래가 있습니다.",
                where_at()
            );
            ensure!(
                section.last_day.is_none_or(|prev| prev <= day),
                "{}: 원장 날짜가 역순입니다.",
                where_at()
            );
            section.last_day = Some(day);
            latest = Some(latest.map_or(day, |old| old.max(day)));
            let debit = won(&row[cols.debit]).with_context(where_at)?;
            let credit = won(&row[cols.credit]).with_context(where_at)?;
            let reported = won(&row[cols.balance]).with_context(where_at)?;
            count_money(magnitude, &[debit, credit])?;
            section.running += section.account.change(debit, credit);
            ensure!(
                section.running == reported,
                "{}: 차변·대변을 반영한 누적 잔액이 원장 잔액과 다릅니다.",
                where_at()
            );

            if day > period.end {
                ignored_after += 1;
                continue;
            }
            let code = vendor_code(&row[cols.code]);
            let name = cell_text(&row[cols.name]);
            ensure!(
                !code.is_empty() && !name.trim().is_empty(),
                "{}: 거래처 코드와 이름을 확인하세요.",
                where_at()
            );
            balances.insert(section.account, section.running);
            let vendor = vendors
                .entry((section.account, code.clone()))
                .or_insert_with(|| Vendor {
                    account: section.account,
                    code,
                    name: name.trim().to_owned(),
                    opening: 0,
                    opening_source: None,
                    transactions: vec![],
                });
            vendor.transactions.push(Transaction {
                date: day,
                memo,
                debit,
                credit,
                source: Location {
                    sheet: sheet_index,
                    row: row_num,
                },
            });
        }
    }
    ensure!(
        found_header && !seen.is_empty(),
        "계정별 원장의 열 제목과 계정 구간을 찾을 수 없습니다."
    );
    Ok(LedgerReading {
        balances,
        latest,
        ignored_after,
        accounts_seen: seen,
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
    let mut vendors = opening_balance(&openings, &mut magnitude)?;
    let reading = read_ledger(&ledger, &period, year, &mut vendors, &mut magnitude)?;
    for (account, total) in &reading.balances {
        let sum: i64 = vendors
            .values()
            .filter(|v| v.account == *account)
            .map(|v| {
                v.opening
                    + v.transactions
                        .iter()
                        .map(|t| account.change(t.debit, t.credit))
                        .sum::<i64>()
            })
            .sum();
        ensure!(
            sum == *total,
            "{} 거래처 잔액 합계가 계정 원장과 다릅니다.",
            account.name()
        );
    }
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
    for account in Account::ALL {
        if !reading.accounts_seen.contains(&account) {
            coverage.push(format!(
                "{} 계정 원장 구간이 입력 파일에 없습니다.",
                account.name()
            ));
        }
    }
    Ok(Input {
        company: company_name,
        period,
        latest: reading.latest,
        coverage,
        vendors: vendors.into_values().collect(),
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
        assert_eq!(automatic.account_balances[&Account::Receivable], 0);
        let report = parse(
            [ledger_bytes, opening_bytes.clone()],
            Some(Period::parse("2026-06", Cadence::HalfYearly)?),
        )?;
        assert_eq!(report.account_balances[&Account::Receivable], 140);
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
        assert_eq!(quarterly.account_balances[&Account::Receivable], 140);
        Ok(())
    }
}
