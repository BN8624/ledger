use crate::import::cell_text;
use crate::model::*;
use crate::review::review;
use anyhow::Result;
use calamine::Data;
use chrono::NaiveDate;
use rust_xlsxwriter::{Color, Format, FormatAlign, FormatBorder, Url, Workbook, Worksheet};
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
    ledger: RawBook,
    openings: RawBook,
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
            ledger: input.ledger,
            openings: input.openings,
        }
    }
}

impl Report {
    pub fn source_sheet_name(&self, source: Location) -> &str {
        &self.ledger[source.sheet].name
    }

    pub fn source_sheet(&self, entry: &PostingReference) -> &str {
        let source = if entry.date.is_some() {
            &self.ledger
        } else {
            &self.openings
        };
        &source[entry.source.sheet].name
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
const INK: u32 = 0x173232;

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

fn local_url(sheet: &str, cell: &str, text: &str) -> Url {
    Url::new(format!("internal:'{}'!{cell}", sheet.replace('\'', "''"))).set_text(text)
}

fn ledger_sheet(
    ws: &mut Worksheet,
    report: &Report,
    row: &ResultRow,
    raw: Option<(&[String], &[String])>,
) -> Result<()> {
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
    if let Some((_, openings)) = raw {
        ws.set_column_width(6, 24)?;
        ws.write_url(0, 6, local_url("요약", "A1", "← 요약"))?;
        if let Some(source) = vendor.opening_source {
            ws.write_url(
                2,
                6,
                local_url(
                    &openings[source.sheet],
                    &format!("A{}", source.row),
                    "원본 초기이월",
                ),
            )?;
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

fn workbook_sheet(wb: &mut Workbook, named: &str, raw: &RawSheet) -> Result<()> {
    let ws = wb.add_worksheet();
    ws.set_name(named)?;
    let width = [14., 42., 16., 36., 18., 18., 18.];
    for (i, size) in width
        .iter()
        .enumerate()
        .take(raw.rows.first().map_or(0, Vec::len))
    {
        ws.set_column_width((i + raw.col_offset) as u16, *size)?;
    }
    let signed = Format::new().set_num_format(MONEY);
    let date = Format::new().set_num_format("yyyy-mm-dd hh:mm");
    for (i, row) in raw.rows.iter().enumerate() {
        let target_row = (i + raw.row_offset) as u32;
        for (j, cell) in row.iter().enumerate() {
            let col = (j + raw.col_offset) as u16;
            match cell {
                Data::Empty => {}
                Data::String(text) if text.is_empty() => {}
                Data::String(text) => {
                    ws.write_string(target_row, col, text)?;
                }
                Data::Int(n) => {
                    ws.write_number_with_format(target_row, col, *n as f64, &signed)?;
                }
                Data::Float(n) => {
                    ws.write_number_with_format(target_row, col, *n, &signed)?;
                }
                Data::Bool(b) => {
                    ws.write_boolean(target_row, col, *b)?;
                }
                Data::DateTime(dt) => {
                    ws.write_number_with_format(target_row, col, dt.as_f64(), &date)?;
                }
                other => {
                    ws.write_string(target_row, col, cell_text(other))?;
                }
            }
        }
    }
    Ok(())
}

/// Which review workbook to build: the typed balances or the anomalies.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Audit {
    Typed,
    Anomaly,
}

impl Audit {
    pub fn label(self) -> &'static str {
        match self {
            Self::Typed => "유형별 거래처원장",
            Self::Anomaly => "이상거래 거래처원장",
        }
    }

    pub fn includes(self, category: Category) -> bool {
        (category == Category::Review) == (self == Self::Anomaly)
    }
}

fn workbook_summary(
    ws: &mut Worksheet,
    report: &Report,
    audit: Audit,
    chosen: &[&ResultRow],
    names: &[String],
    raw_ledger: &[String],
    raw_openings: &[String],
) -> Result<()> {
    let title = Format::new()
        .set_font_size(18)
        .set_bold()
        .set_font_color(Color::RGB(INK));
    let header = Format::new()
        .set_bold()
        .set_font_color(Color::White)
        .set_background_color(Color::RGB(INK));
    let number = Format::new().set_num_format(MONEY);
    let info = Format::new().set_font_color(Color::RGB(0x566666));
    ws.set_screen_gridlines(false);
    for (i, width) in [24., 16., 14., 34., 17., 18., 18., 18., 17., 54.]
        .into_iter()
        .enumerate()
    {
        ws.set_column_width(i as u16, width)?;
    }
    ws.merge_range(0, 0, 0, 9, audit.label(), &title)?;
    ws.merge_range(
        1,
        0,
        1,
        9,
        &format!(
            "{}  ·  {}  ·  원장 마지막 거래일 {}  ·  잔액 0원 제외 {}건",
            report.company,
            report.period.label(),
            report.latest.map_or("없음".into(), |d| d.to_string()),
            report.zero
        ),
        &info,
    )?;
    let mut top = 2;
    for note in &report.coverage {
        ws.merge_range(top, 0, top, 9, note, &info)?;
        top += 1;
    }
    if let Some(name) = raw_ledger.first() {
        ws.write_url(top, 0, local_url(name, "A1", "원본원장 보기"))?;
    }
    if let Some(name) = raw_openings.first() {
        ws.write_url(top, 3, local_url(name, "A1", "원본 초기이월 보기"))?;
    }
    if audit == Audit::Anomaly && !report.unassigned.is_empty() {
        let caption = format!("코드 없는 전표 {}건", report.unassigned.len());
        ws.write_url(top, 6, local_url("코드_없는_전표", "A1", &caption))?;
    }
    let truncation_count: usize = chosen.iter().map(|row| row.truncations.len()).sum();
    if truncation_count != 0 {
        let caption = format!("절사 차액 확인 {truncation_count}건");
        ws.write_url(top, 8, local_url("절사_차액", "A1", &caption))?;
    }
    top += 2;
    let categories: Vec<_> = Category::ALL
        .into_iter()
        .filter(|&category| audit.includes(category))
        .collect();
    let labels = std::iter::once("계정과목")
        .chain(categories.iter().map(|c| c.name()))
        .chain(["대상 건수"]);
    ws.write_row_with_format(top, 0, labels, &header)?;
    for account in report.balances.keys() {
        top += 1;
        ws.write_string(top, 0, account.name())?;
        let mut count = 0;
        for (i, &category) in categories.iter().enumerate() {
            let n = chosen
                .iter()
                .filter(|r| &r.vendor.account == account && r.category == category)
                .count();
            ws.write_number(top, i as u16 + 1, n as f64)?;
            count += n;
        }
        ws.write_number(top, categories.len() as u16 + 1, count as f64)?;
    }
    top += 2;
    ws.write_row_with_format(
        top,
        0,
        [
            "유형",
            "계정과목",
            "코드",
            "거래처",
            "기초이월 잔액",
            "직전월 이전분",
            "직전월분",
            "마감월분",
            "최종 잔액",
            "분류 근거",
        ],
        &header,
    )?;
    ws.set_freeze_panes(top + 1, 0)?;
    ws.autofilter(top, 0, top + chosen.len() as u32, 9)?;
    for (i, row) in chosen.iter().enumerate() {
        let r = top + i as u32 + 1;
        ws.write_row(
            r,
            0,
            [
                row.category.name(),
                row.vendor.account.name(),
                &row.vendor.code,
            ],
        )?;
        ws.write_url(r, 3, local_url(&names[i], "A1", &row.vendor.name))?;
        for (k, value) in row.buckets.iter().copied().chain([row.balance]).enumerate() {
            ws.write_number_with_format(r, 4 + k as u16, value as f64, &number)?;
        }
        ws.write_string(r, 9, &row.reason)?;
    }
    Ok(())
}

fn evidence_sheet(
    wb: &mut Workbook,
    chosen: &[&ResultRow],
    raw_ledger: &[String],
    raw_openings: &[String],
) -> Result<()> {
    let ws = wb.add_worksheet();
    ws.set_name("잔액_확인근거")?;
    ws.set_screen_gridlines(false);
    let header = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(INK))
        .set_font_color(Color::White);
    let won = Format::new().set_num_format(MONEY);
    for (i, width) in [17., 14., 31., 16., 44., 18., 18., 48., 20.]
        .into_iter()
        .enumerate()
    {
        ws.set_column_width(i as u16, width)?;
    }
    ws.write_row_with_format(
        0,
        0,
        [
            "계정과목",
            "코드",
            "거래처",
            "날짜",
            "적요",
            "발생·정산액",
            "미정산 금액",
            "대응 근거",
            "원본 행",
        ],
        &header,
    )?;
    ws.set_freeze_panes(1, 0)?;
    let mut target = 1;
    for row in chosen {
        for e in &row.evidence {
            ws.write_row(
                target,
                0,
                [
                    row.vendor.account.name(),
                    &row.vendor.code,
                    &row.vendor.name,
                ],
            )?;
            if let Some(day) = e.date {
                ws.write_string(target, 3, day.to_string())?;
            }
            ws.write_string(target, 4, &e.memo)?;
            ws.write_number_with_format(target, 5, e.amount as f64, &won)?;
            if e.remaining != 0 {
                ws.write_number_with_format(target, 6, e.remaining as f64, &won)?;
            }
            ws.write_string(target, 7, &e.note)?;
            let names = if e.opening { raw_openings } else { raw_ledger };
            ws.write_url(
                target,
                8,
                local_url(
                    &names[e.source.sheet],
                    &format!("A{}", e.source.row),
                    &format!("{}행", e.source.row),
                ),
            )?;
            target += 1;
        }
    }
    if target > 1 {
        ws.autofilter(0, 0, target - 1, 8)?;
    }
    Ok(())
}

fn unassigned_sheet(wb: &mut Workbook, report: &Report, raw_ledger: &[String]) -> Result<()> {
    let ws = wb.add_worksheet();
    ws.set_name("코드_없는_전표")?;
    ws.set_screen_gridlines(false);
    let header = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(INK))
        .set_font_color(Color::White);
    let number = Format::new().set_num_format(MONEY);
    for (col, width) in [18., 15., 34., 42., 17., 17., 17., 22.]
        .into_iter()
        .enumerate()
    {
        ws.set_column_width(col as u16, width)?;
    }
    ws.write_row_with_format(
        0,
        0,
        [
            "계정과목",
            "날짜",
            "원장 거래처명",
            "적요",
            "차변",
            "대변",
            "계정 원장 잔액",
            "원본 행",
        ],
        &header,
    )?;
    for (i, entry) in report.unassigned.iter().enumerate() {
        let row = i as u32 + 1;
        let tx = &entry.transaction;
        ws.write_string(row, 0, entry.account.name())?;
        ws.write_string(row, 1, tx.date.to_string())?;
        ws.write_row(row, 2, [&entry.name, &tx.memo])?;
        for (column, amount) in [(4, tx.debit), (5, tx.credit), (6, entry.balance)] {
            ws.write_number_with_format(row, column, amount as f64, &number)?;
        }
        let cell = format!("A{}", tx.source.row);
        let caption = format!(
            "{} {}행",
            report.source_sheet_name(tx.source),
            tx.source.row
        );
        ws.write_url(
            row,
            7,
            local_url(&raw_ledger[tx.source.sheet], &cell, &caption),
        )?;
    }
    ws.set_freeze_panes(1, 0)?;
    ws.autofilter(0, 0, report.unassigned.len() as u32, 7)?;
    Ok(())
}

fn truncations_sheet(
    workbook: &mut Workbook,
    chosen: &[&ResultRow],
    raw_ledger: &[String],
    raw_openings: &[String],
) -> Result<()> {
    let ws = workbook.add_worksheet();
    ws.set_name("절사_차액")?;
    ws.set_screen_gridlines(false);
    let header = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(INK))
        .set_font_color(Color::White);
    let money = Format::new().set_num_format(MONEY);
    for (col, width) in [18., 14., 32., 18., 18., 16., 30., 27.]
        .into_iter()
        .enumerate()
    {
        ws.set_column_width(col as u16, width)?;
    }
    ws.write_row_with_format(
        0,
        0,
        [
            "계정과목",
            "코드",
            "거래처",
            "발생액",
            "지급액",
            "차액",
            "발생 원본",
            "지급 원본",
        ],
        &header,
    )?;
    let mut target = 1;
    for row in chosen {
        for entry in &row.truncations {
            ws.write_row(
                target,
                0,
                [
                    row.vendor.account.name(),
                    &row.vendor.code,
                    &row.vendor.name,
                ],
            )?;
            for (col, amount) in [entry.accrued, entry.paid, entry.difference()]
                .into_iter()
                .enumerate()
            {
                ws.write_number_with_format(target, 3 + col as u16, amount as f64, &money)?;
            }
            for (col, posting) in [(6, &entry.charges[0]), (7, &entry.payment)] {
                let sheets = if posting.date.is_some() {
                    raw_ledger
                } else {
                    raw_openings
                };
                let date = posting
                    .date
                    .map_or("전기이월".to_owned(), |day| day.to_string());
                let mut caption = format!("{date} · {}행", posting.source.row);
                if col == 6 && entry.charges.len() > 1 {
                    write!(&mut caption, " 외 {}건", entry.charges.len() - 1)?;
                }
                ws.write_url(
                    target,
                    col,
                    local_url(
                        &sheets[posting.source.sheet],
                        &format!("A{}", posting.source.row),
                        &caption,
                    ),
                )?;
            }
            target += 1;
        }
    }
    ws.set_freeze_panes(1, 0)?;
    ws.autofilter(0, 0, target - 1, 7)?;
    Ok(())
}

pub fn excel(report: &Report, chosen: &[&ResultRow], audit: Option<Audit>) -> Result<Vec<u8>> {
    let mut workbook = Workbook::new();
    let mut used: BTreeSet<String> = [
        "요약".into(),
        "잔액_확인근거".into(),
        "코드_없는_전표".into(),
        "절사_차액".into(),
    ]
    .into_iter()
    .collect();
    let raw_ledger: Vec<_> = report
        .ledger
        .iter()
        .enumerate()
        .map(|(i, _)| {
            sheet_name(
                &if i == 0 {
                    "원본원장".into()
                } else {
                    format!("원본원장_{}", i + 1)
                },
                &mut used,
            )
        })
        .collect();
    let raw_openings: Vec<_> = report
        .openings
        .iter()
        .enumerate()
        .map(|(i, _)| {
            sheet_name(
                &if i == 0 {
                    "원본_초기이월".into()
                } else {
                    format!("원본_초기이월_{}", i + 1)
                },
                &mut used,
            )
        })
        .collect();
    let names: Vec<_> = chosen
        .iter()
        .map(|row| {
            sheet_name(
                &format!(
                    "{} {} {}",
                    row.vendor.code,
                    row.vendor.account.key(),
                    row.vendor.name
                ),
                &mut used,
            )
        })
        .collect();

    if let Some(audit) = audit {
        workbook_summary(
            workbook.add_worksheet().set_name("요약")?,
            report,
            audit,
            chosen,
            &names,
            &raw_ledger,
            &raw_openings,
        )?;
    }
    for (row, name) in chosen.iter().zip(names) {
        let ws = workbook.add_worksheet();
        ws.set_name(&name)?;
        ledger_sheet(
            ws,
            report,
            row,
            audit.map(|_| (raw_ledger.as_slice(), raw_openings.as_slice())),
        )?;
    }
    if audit.is_some() {
        if audit == Some(Audit::Anomaly) && !report.unassigned.is_empty() {
            unassigned_sheet(&mut workbook, report, &raw_ledger)?;
        }
        evidence_sheet(&mut workbook, chosen, &raw_ledger, &raw_openings)?;
        if chosen.iter().any(|row| !row.truncations.is_empty()) {
            truncations_sheet(&mut workbook, chosen, &raw_ledger, &raw_openings)?;
        }
        for (sheet, name) in report
            .ledger
            .iter()
            .zip(&raw_ledger)
            .chain(report.openings.iter().zip(&raw_openings))
        {
            workbook_sheet(&mut workbook, name, sheet)?;
        }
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
    use calamine::{Reader, open_workbook_auto_from_rs};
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
        let mut book = open(excel(&report, &chosen, None)?)?;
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
    fn anomaly_workbook_adds_codeless_postings_and_truncations() -> anyhow::Result<()> {
        let report = report("검증 거래처")?;
        let chosen = rows(&report, &[TRUNCATED]);
        let mut book = open(excel(&report, &chosen, Some(Audit::Anomaly))?)?;
        assert_eq!(
            book.sheet_names(),
            [
                "요약",
                "000456 112 절사 거래처",
                "코드_없는_전표",
                "잔액_확인근거",
                "절사_차액",
                "원본원장",
                "원본_초기이월",
            ]
        );

        assert_eq!(cell(&mut book, "요약", 0, 0), text("이상거래 거래처원장"));
        let range = book.worksheet_range("요약")?;
        let vendor_row = range
            .rows()
            .position(|row| row.get(2) == Some(&text("000456")))
            .expect("summary lists the vendor");
        let row = &range.rows().nth(vendor_row).unwrap();
        assert_eq!(row[0], text("이상거래"));
        assert_eq!(row[1], text("공사미수금"));
        assert_eq!(row[3], text("절사 거래처"));
        assert_eq!(row[8], Data::Float(200.0));

        let sheet = "코드_없는_전표";
        assert_eq!(cell(&mut book, sheet, 1, 0), text("공사미수금"));
        assert_eq!(cell(&mut book, sheet, 1, 1), text("2026-11-30"));
        assert_eq!(cell(&mut book, sheet, 1, 3), text("코드 없는 전표"));
        assert_eq!(cell(&mut book, sheet, 1, 5), Data::Float(100.0));
        assert_eq!(cell(&mut book, sheet, 1, 6), Data::Float(900.0));
        assert_eq!(cell(&mut book, sheet, 1, 7), text("Sheet1 10행"));

        let sheet = "절사_차액";
        let amounts: Vec<_> = (3..6).map(|col| cell(&mut book, sheet, 1, col)).collect();
        assert_eq!(
            amounts,
            [
                Data::Float(750_200.0),
                Data::Float(750_000.0),
                Data::Float(200.0)
            ]
        );
        assert_eq!(cell(&mut book, sheet, 1, 6), text("2026-11-30 · 11행"));
        assert_eq!(cell(&mut book, sheet, 1, 7), text("2026-11-30 · 12행"));

        // The raw source sheets keep their original cell positions.
        assert_eq!(cell(&mut book, "원본원장", 10, 1), text("절사 검증용 거래"));
        assert_eq!(cell(&mut book, "원본_초기이월", 2, 4), Data::Float(5000.0));
        Ok(())
    }

    #[test]
    fn typed_workbook_omits_anomaly_only_sheets() -> anyhow::Result<()> {
        let report = report("검증 거래처")?;
        let chosen: Vec<_> = report
            .rows
            .iter()
            .filter(|row| row.category != Category::Review)
            .collect();
        let mut book = open(excel(&report, &chosen, Some(Audit::Typed))?)?;
        assert_eq!(
            book.sheet_names(),
            [
                "요약",
                "000789 112 검증 거래처",
                "000123 108 이월 거래처",
                "잔액_확인근거",
                "원본원장",
                "원본_초기이월",
            ]
        );
        let evidence = book.worksheet_range("잔액_확인근거")?;
        let notes: Vec<_> = evidence
            .rows()
            .skip(1)
            .map(|row| (row[1].to_string(), row[8].to_string()))
            .collect();
        assert_eq!(
            notes,
            [
                ("000789".into(), "9행".into()),
                ("000123".into(), "3행".into())
            ]
        );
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
