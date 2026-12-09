use crate::model::*;
use crate::review::review;
use anyhow::Result;
use chrono::NaiveDate;
use rust_xlsxwriter::{Color, Format, FormatAlign, FormatBorder, Workbook, Worksheet};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub struct Report {
    pub company: String,
    pub period: Period,
    pub latest: Option<NaiveDate>,
    pub coverage: Vec<String>,
    pub balances: BTreeMap<Account, i64>,
    pub rows: Vec<ResultRow>,
    pub unassigned: Vec<Unassigned>,
    pub zero: usize,
    /// Sheet names of the two input files, for pointing at source rows.
    ledger_sheets: Vec<String>,
    opening_sheets: Vec<String>,
}

impl From<Input> for Report {
    fn from(input: Input) -> Self {
        let count = input.vendors.len();
        let mut rows: Vec<_> = input
            .vendors
            .into_iter()
            .filter_map(|vendor| review(vendor, input.period.end))
            .collect();
        rows.sort_by(|a, b| {
            (a.category, &a.vendor.account)
                .cmp(&(b.category, &b.vendor.account))
                .then_with(|| b.balance.unsigned_abs().cmp(&a.balance.unsigned_abs()))
                .then_with(|| a.vendor.code.cmp(&b.vendor.code))
        });
        Self {
            company: input.company,
            period: input.period,
            latest: input.latest,
            coverage: input.coverage,
            balances: input.account_balances,
            zero: count - rows.len(),
            rows,
            unassigned: input.unassigned,
            ledger_sheets: sheet_names(input.ledger),
            opening_sheets: sheet_names(input.openings),
        }
    }
}

fn sheet_names(book: RawBook) -> Vec<String> {
    book.into_iter().map(|sheet| sheet.name).collect()
}

impl Report {
    pub fn source_sheet_name(&self, source: Location) -> &str {
        &self.ledger_sheets[source.sheet]
    }

    pub fn source_sheet(&self, entry: &PostingReference) -> &str {
        let sheets = if entry.date.is_some() {
            &self.ledger_sheets
        } else {
            &self.opening_sheets
        };
        &sheets[entry.source.sheet]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum LineKind {
    Opening,
    Transaction,
    Month,
    Cumulative,
}

#[derive(Serialize)]
pub(crate) struct Line<'a> {
    date: Option<NaiveDate>,
    memo: &'a str,
    debit: i64,
    credit: i64,
    balance: Option<i64>,
    kind: LineKind,
}

fn totals<'a>(lines: &mut Vec<Line<'a>>, month: (i64, i64), cumulative: (i64, i64)) {
    lines.push(Line {
        date: None,
        memo: "[ 월     계 ]",
        debit: month.0,
        credit: month.1,
        balance: None,
        kind: LineKind::Month,
    });
    lines.push(Line {
        date: None,
        memo: "[ 누     계 ]",
        debit: cumulative.0,
        credit: cumulative.1,
        balance: None,
        kind: LineKind::Cumulative,
    });
}

pub(crate) fn ledger_lines(vendor: &Vendor) -> Vec<Line<'_>> {
    let mut lines = Vec::with_capacity(vendor.transactions.len() + 25);
    let mut balance = vendor.opening;
    let mut cumulative = vendor.account.opening_columns(balance);
    if balance != 0 {
        lines.push(Line {
            date: None,
            memo: "전기이월",
            debit: cumulative.0,
            credit: cumulative.1,
            balance: Some(balance),
            kind: LineKind::Opening,
        });
    }
    let mut current = None;
    let mut month = (0, 0);
    for tx in &vendor.transactions {
        let when = month_index(tx.date);
        if current.is_some_and(|p| p != when) {
            totals(&mut lines, month, cumulative);
            month = (0, 0);
        }
        current = Some(when);
        balance += vendor.account.change(tx.debit, tx.credit);
        month.0 += tx.debit;
        month.1 += tx.credit;
        cumulative.0 += tx.debit;
        cumulative.1 += tx.credit;
        lines.push(Line {
            date: Some(tx.date),
            memo: &tx.memo,
            debit: tx.debit,
            credit: tx.credit,
            balance: Some(balance),
            kind: LineKind::Transaction,
        });
    }
    if current.is_some() {
        totals(&mut lines, month, cumulative);
    }
    lines
}

const HEADERS: [&str; 5] = ["날짜", "적요", "차변", "대변", "잔액"];
const MONEY: &str = "#,##0;[Red]-#,##0;0";
const GRAY: u32 = 0xD4D4D4;

fn sheet_name(raw: &str, used: &mut BTreeSet<String>) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '[' | ']' | ':' | '*' | '?' | '/' | '\\') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    for count in 1.. {
        let suffix = if count == 1 {
            String::new()
        } else {
            format!(" {count}")
        };
        let budget = 31 - suffix.len();
        let mut len = 0;
        let stem: String = clean
            .trim_matches(['\'', ' '])
            .chars()
            .take_while(|c| {
                len += c.len_utf16();
                len <= budget
            })
            .collect();
        let name = format!("{}{suffix}", stem.trim_end_matches(['\'', ' ']));
        if used.insert(name.to_lowercase()) {
            return name;
        }
    }
    unreachable!()
}

fn ledger_sheet(ws: &mut Worksheet, report: &Report, row: &ResultRow) -> Result<()> {
    let vendor = &row.vendor;
    let title = Format::new()
        .set_font_name("돋움체")
        .set_font_size(19)
        .set_align(FormatAlign::Center)
        .set_align(FormatAlign::VerticalCenter);
    let text = Format::new()
        .set_font_name("바탕체")
        .set_font_size(9)
        .set_align(FormatAlign::VerticalCenter);
    let centered = text.clone().set_align(FormatAlign::Center);
    let right = text.clone().set_align(FormatAlign::Right).set_shrink();
    let header = centered
        .clone()
        .set_font_name("돋움체")
        .set_background_color(Color::RGB(GRAY))
        .set_border_top(FormatBorder::Medium)
        .set_border_bottom(FormatBorder::Medium)
        .set_border_right(FormatBorder::Thin);
    let wrapped = text.clone().set_text_wrap();
    let number = right.clone().set_num_format(MONEY);
    let month = text
        .clone()
        .set_border_top(FormatBorder::Thin)
        .set_background_color(Color::RGB(GRAY));
    let cumulative = text
        .clone()
        .set_border_bottom(FormatBorder::Medium)
        .set_background_color(Color::RGB(GRAY));
    let total_text = [month, cumulative];
    let total_number = total_text
        .clone()
        .map(|f| f.set_align(FormatAlign::Right).set_num_format(MONEY));

    for (i, width) in [7., 32., 17., 17., 22.].into_iter().enumerate() {
        ws.set_column_width(i as u16, width)?;
    }
    ws.set_screen_gridlines(false);
    ws.merge_range(0, 0, 0, 4, "거래처 원장(내용)", &title)?;
    ws.set_row_height(0, 24.15)?;
    ws.merge_range(2, 0, 2, 4, &report.period.label(), &centered)?;
    ws.merge_range(5, 0, 5, 1, &format!("회사명 : {}", report.company), &text)?;
    ws.write_string_with_format(
        6,
        1,
        format!("계정과목 : {}", vendor.account.label()),
        &text,
    )?;
    ws.merge_range(
        6,
        2,
        6,
        4,
        &format!("거래처 : [{}] {}", vendor.code, vendor.name),
        &right,
    )?;
    ws.set_row_height(7, 3)?;
    for (i, col) in HEADERS.into_iter().enumerate() {
        ws.write_string_with_format(8, i as u16, col, &header)?;
    }
    let lines = ledger_lines(vendor);
    for (i, line) in lines.iter().enumerate() {
        let target = 9 + i as u32;
        ws.set_row_height(target, 16.1)?;
        if let Some(date) = line.date {
            ws.write_string_with_format(target, 0, date.format("%m-%d").to_string(), &centered)?;
        }
        let subtotal = match line.kind {
            LineKind::Month => Some(0),
            LineKind::Cumulative => Some(1),
            _ => None,
        };
        if let Some(k) = subtotal {
            ws.write_blank(target, 0, &total_text[k])?;
            ws.write_string_with_format(target, 1, line.memo, &total_text[k])?;
            ws.write_blank(target, 4, &total_text[k])?;
        } else {
            ws.write_string_with_format(target, 1, line.memo, &wrapped)?;
            let units: usize = line
                .memo
                .chars()
                .map(|ch| if ch.is_ascii() { 1 } else { 2 })
                .sum();
            if units > 28 {
                ws.set_row_height(target, (units.div_ceil(28) as f64 * 11.0 + 3.0).min(150.0))?;
            }
        }
        for (col, amount) in [(2, line.debit), (3, line.credit)] {
            let format = subtotal.map_or(&number, |k| &total_number[k]);
            if amount != 0 {
                ws.write_number_with_format(target, col, amount as f64, format)?;
            } else if subtotal.is_some() {
                ws.write_blank(target, col, format)?;
            }
        }
        if let Some(value) = line.balance {
            ws.write_number_with_format(target, 4, value as f64, &number)?;
        }
    }
    ws.set_freeze_panes(9, 0)?;
    ws.set_paper_size(9);
    ws.set_portrait();
    ws.set_print_fit_to_pages(1, 0);
    ws.set_print_center_horizontally(true);
    ws.set_print_area(0, 0, 8 + lines.len() as u32, 4)?;
    ws.set_repeat_rows(5, 8)?;
    Ok(())
}

pub fn excel(report: &Report, chosen: &[&ResultRow]) -> Result<Vec<u8>> {
    let mut workbook = Workbook::new();
    let mut used = BTreeSet::new();
    for row in chosen {
        let vendor = &row.vendor;
        let name = format!("{} {} {}", vendor.code, vendor.account.key(), vendor.name);
        let ws = workbook.add_worksheet();
        ws.set_name(sheet_name(&name, &mut used))?;
        ledger_sheet(ws, report, row)?;
    }
    Ok(workbook.save_to_buffer()?)
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn comma(won: i64) -> String {
    let digits = won.unsigned_abs().to_string();
    let mut text = String::new();
    if won < 0 {
        text.push('-');
    }
    for (i, digit) in digits.bytes().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit as char);
    }
    text
}

pub fn print_html(report: &Report, chosen: &[&ResultRow]) -> String {
    let mut html = format!(
        r#"<!doctype html><html lang="ko"><meta charset="utf-8"><title>거래처 원장 인쇄</title>
<style>{}</style><body><aside><button id="print-button" type="button">인쇄</button>
<span>원장 {}건 · A4 세로</span></aside><main>"#,
        include_str!("../web/print.css"),
        chosen.len()
    );
    for row in chosen {
        let vendor = &row.vendor;
        let _ = write!(html, "<section><table><colgroup><col class=\"date\"><col class=\"memo\"><col><col><col></colgroup>
<thead><tr><td class=\"title\" colspan=\"5\">거래처 원장(내용)</td></tr>
<tr><td class=\"period\" colspan=\"5\">{}</td></tr><tr><td colspan=\"5\" class=\"company\">회사명 : {}</td></tr>
<tr><td class=\"account\" colspan=\"2\">계정과목 : {}</td><td class=\"vendor\" colspan=\"3\">거래처 : [{}] {}</td></tr><tr>",
            report.period.label(), escape(&report.company), escape(&vendor.account.label()),
            escape(&vendor.code), escape(&vendor.name));
        for header in HEADERS {
            let _ = write!(html, "<th scope=\"col\">{header}</th>");
        }
        html.push_str("</tr></thead><tbody>");
        for line in ledger_lines(vendor) {
            let style = match line.kind {
                LineKind::Month => "month",
                LineKind::Cumulative => "cumulative",
                _ => "",
            };
            let day = line
                .date
                .map_or_else(String::new, |d| d.format("%m-%d").to_string());
            let debit = if line.debit == 0 {
                String::new()
            } else {
                comma(line.debit)
            };
            let credit = if line.credit == 0 {
                String::new()
            } else {
                comma(line.credit)
            };
            let balance = line.balance.map_or_else(String::new, comma);
            let _ = write!(
                html,
                "<tr class=\"{style}\"><td>{day}</td><td>{}</td><td>{debit}</td><td>{credit}</td><td>{balance}</td></tr>",
                escape(line.memo)
            );
        }
        html.push_str("</tbody></table></section>");
    }
    html.push_str("</main></body></html>");
    html
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{self, OPENING, RECENT, TRUNCATED};
    use calamine::{Data, Reader, open_workbook_auto_from_rs};
    use std::io::Cursor;

    type Book = calamine::Sheets<Cursor<Vec<u8>>>;

    fn report(recent_name: &str) -> anyhow::Result<Report> {
        Ok(Report::from(crate::import::parse(fixture::books(
            recent_name,
        )?)?))
    }

    fn rows<'a>(report: &'a Report, keys: &[&str]) -> Vec<&'a ResultRow> {
        keys.iter()
            .map(|key| {
                report
                    .rows
                    .iter()
                    .find(|row| row.vendor.key() == *key)
                    .unwrap_or_else(|| panic!("missing {key}"))
            })
            .collect()
    }

    fn open(bytes: Vec<u8>) -> anyhow::Result<Book> {
        Ok(open_workbook_auto_from_rs(Cursor::new(bytes))?)
    }

    fn cell(book: &mut Book, sheet: &str, row: u32, col: u32) -> Data {
        let range = book.worksheet_range(sheet).unwrap();
        range.get_value((row, col)).cloned().unwrap_or(Data::Empty)
    }

    fn text(value: &str) -> Data {
        Data::String(value.into())
    }

    #[test]
    fn delivery_workbook_holds_only_the_chosen_ledgers() -> anyhow::Result<()> {
        let report = report("검증 거래처")?;
        let chosen = rows(&report, &[RECENT, OPENING, TRUNCATED]);
        let mut book = open(excel(&report, &chosen)?)?;
        assert_eq!(
            book.sheet_names(),
            [
                "000789 112 검증 거래처",
                "000123 108 이월 거래처",
                "000456 112 절사 거래처"
            ]
        );

        let sheet = "000789 112 검증 거래처";
        assert_eq!(cell(&mut book, sheet, 0, 0), text("거래처 원장(내용)"));
        assert_eq!(
            cell(&mut book, sheet, 2, 0),
            text("2026.01.01 ~ 2026.11.30")
        );
        assert_eq!(cell(&mut book, sheet, 5, 0), text("회사명 : 출력검증"));
        assert_eq!(
            cell(&mut book, sheet, 6, 1),
            text("계정과목 : [112]공사미수금")
        );
        assert_eq!(
            cell(&mut book, sheet, 6, 2),
            text("거래처 : [000789] 검증 거래처")
        );
        for (col, header) in HEADERS.iter().enumerate() {
            assert_eq!(cell(&mut book, sheet, 8, col as u32), text(header));
        }
        // Transaction, then the month and cumulative totals.
        assert_eq!(cell(&mut book, sheet, 9, 0), text("11-30"));
        assert_eq!(cell(&mut book, sheet, 9, 1), text("검증용 거래"));
        assert_eq!(cell(&mut book, sheet, 9, 2), Data::Float(1000.0));
        assert_eq!(cell(&mut book, sheet, 9, 4), Data::Float(1000.0));
        assert_eq!(cell(&mut book, sheet, 10, 1), text("[ 월     계 ]"));
        assert_eq!(cell(&mut book, sheet, 11, 1), text("[ 누     계 ]"));
        assert_eq!(cell(&mut book, sheet, 11, 2), Data::Float(1000.0));
        assert_eq!(cell(&mut book, sheet, 12, 1), Data::Empty);

        // An untouched opening balance prints as a single 전기이월 line.
        let sheet = "000123 108 이월 거래처";
        assert_eq!(cell(&mut book, sheet, 9, 1), text("전기이월"));
        assert_eq!(cell(&mut book, sheet, 9, 2), Data::Float(5000.0));
        assert_eq!(cell(&mut book, sheet, 9, 4), Data::Float(5000.0));
        assert_eq!(cell(&mut book, sheet, 10, 1), Data::Empty);

        // Debits and credits stay in their own columns, and the balance runs down.
        let sheet = "000456 112 절사 거래처";
        let amounts = |book: &mut Book, row| -> Vec<Data> {
            (2..5).map(|col| cell(book, sheet, row, col)).collect()
        };
        assert_eq!(
            amounts(&mut book, 9),
            [Data::Float(750_200.0), Data::Empty, Data::Float(750_200.0)]
        );
        assert_eq!(
            amounts(&mut book, 10),
            [Data::Empty, Data::Float(750_000.0), Data::Float(200.0)]
        );
        for total in [11, 12] {
            assert_eq!(
                amounts(&mut book, total),
                [Data::Float(750_200.0), Data::Float(750_000.0), Data::Empty]
            );
        }
        Ok(())
    }

    #[test]
    fn print_page_escapes_vendor_text() -> anyhow::Result<()> {
        let report = report("<b>A&B</b>")?;
        let chosen = rows(&report, &[RECENT, OPENING]);
        let html = print_html(&report, &chosen);
        assert_eq!(html.matches("<section>").count(), 2);
        assert!(html.contains("원장 2건 · A4 세로"));
        assert!(html.contains("거래처 : [000789] &lt;b&gt;A&amp;B&lt;/b&gt;"));
        assert!(!html.contains("<b>"));
        assert!(
            html.contains(
                "<td>11-30</td><td>검증용 거래</td><td>1,000</td><td></td><td>1,000</td>"
            )
        );
        Ok(())
    }

    #[test]
    fn sheet_names_fit_excel_rules() {
        let mut used = BTreeSet::from(["요약".to_owned()]);
        assert_eq!(sheet_name("요약", &mut used), "요약 2");
        assert_eq!(sheet_name("a/b:c*d?[e]", &mut used), "a b c d  e");
        let long = "가".repeat(40);
        let first = sheet_name(&long, &mut used);
        let second = sheet_name(&long, &mut used);
        assert_eq!(first.chars().count(), 31);
        assert_eq!(second, format!("{} 2", "가".repeat(29)));
        assert_eq!(sheet_name("ABC", &mut used), "ABC");
        assert_eq!(sheet_name("abc", &mut used), "abc 2");
    }

    #[test]
    fn comma_groups_thousands() {
        assert_eq!(comma(0), "0");
        assert_eq!(comma(999), "999");
        assert_eq!(comma(1000), "1,000");
        assert_eq!(comma(-1_234_567), "-1,234,567");
    }
}
