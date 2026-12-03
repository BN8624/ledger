use anyhow::{Result, ensure};
use calamine::Data;
use chrono::{Datelike, NaiveDate};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BalanceSide {
    Debit,
    Credit,
}

impl BalanceSide {
    pub fn change(self, debit: i64, credit: i64) -> i64 {
        match self {
            Self::Debit => debit - credit,
            Self::Credit => credit - debit,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Account {
    pub code: String,
    pub name: String,
    pub side: BalanceSide,
}

impl Account {
    pub fn key(&self) -> &str {
        if self.code.is_empty() {
            &self.name
        } else {
            &self.code
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn label(&self) -> String {
        if self.code.is_empty() {
            self.name.clone()
        } else {
            format!("[{}]{}", self.code, self.name)
        }
    }

    pub fn debit_normal(&self) -> bool {
        self.side == BalanceSide::Debit
    }

    pub fn change(&self, debit: i64, credit: i64) -> i64 {
        self.side.change(debit, credit)
    }

    pub fn opening_columns(&self, value: i64) -> (i64, i64) {
        if self.debit_normal() {
            (value, 0)
        } else {
            (0, value)
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cadence {
    Monthly,
    Quarterly,
    HalfYearly,
    Annually,
}

impl Cadence {
    pub fn accepts(self, month: u32) -> bool {
        let step = match self {
            Self::Monthly => 1,
            Self::Quarterly => 3,
            Self::HalfYearly => 6,
            Self::Annually => 12,
        };
        month.is_multiple_of(step)
    }
}

pub struct Period {
    pub start: NaiveDate,
    pub end: NaiveDate,
}

impl Period {
    pub fn parse(value: &str, cadence: Cadence) -> Result<Self> {
        let date = NaiveDate::parse_from_str(&format!("{value}-01"), "%Y-%m-%d")
            .map_err(|_| anyhow::anyhow!("마감월을 선택하세요."))?;
        ensure!(
            (1900..9999).contains(&date.year()),
            "검토 연도를 확인하세요."
        );
        ensure!(
            cadence.accepts(date.month()),
            "확인 주기에 해당하는 마감월을 선택하세요."
        );
        Ok(Self {
            start: NaiveDate::from_ymd_opt(date.year(), 1, 1).unwrap(),
            end: date
                .checked_add_months(chrono::Months::new(1))
                .and_then(|day| day.pred_opt())
                .unwrap(),
        })
    }

    pub fn label(&self) -> String {
        format!(
            "{} ~ {}",
            self.start.format("%Y.%m.%d"),
            self.end.format("%Y.%m.%d")
        )
    }
}

pub fn month_index(date: NaiveDate) -> i32 {
    date.year() * 12 + date.month0() as i32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    pub sheet: usize,
    pub row: usize,
}

#[derive(Debug)]
pub struct RawSheet {
    pub name: String,
    pub row_offset: usize,
    pub col_offset: usize,
    pub rows: Vec<Vec<Data>>,
}

pub type RawBook = Vec<RawSheet>;

#[derive(Clone, Debug)]
pub struct Transaction {
    pub date: NaiveDate,
    pub memo: String,
    pub debit: i64,
    pub credit: i64,
    pub source: Location,
}

#[derive(Debug)]
pub struct Vendor {
    pub account: Account,
    pub code: String,
    pub name: String,
    pub opening: i64,
    pub opening_source: Option<Location>,
    pub transactions: Vec<Transaction>,
}

impl Vendor {
    pub fn key(&self) -> String {
        format!("{}:{}", self.account.key(), self.code)
    }
}

pub struct Unassigned {
    pub account: Account,
    pub transaction: Transaction,
    pub name: String,
    pub balance: i64,
}

pub struct Input {
    pub company: String,
    pub period: Period,
    pub latest: Option<NaiveDate>,
    pub coverage: Vec<String>,
    pub vendors: Vec<Vendor>,
    pub unassigned: Vec<Unassigned>,
    pub account_balances: BTreeMap<Account, i64>,
    pub ledger: RawBook,
    pub openings: RawBook,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Recent = 1,
    TwoMonths,
    Opening,
    Review,
}

impl Category {
    pub const ALL: [Self; 4] = [Self::Recent, Self::TwoMonths, Self::Opening, Self::Review];

    pub fn name(self) -> &'static str {
        match self {
            Self::Recent => "마감월 발생분",
            Self::TwoMonths => "두 달 뒤 정산",
            Self::Opening => "기초이월 그대로",
            Self::Review => "이상거래",
        }
    }
}

#[derive(Debug)]
pub struct Evidence {
    pub source: Location,
    pub opening: bool,
    pub date: Option<NaiveDate>,
    pub memo: String,
    pub amount: i64,
    pub remaining: i64,
    pub note: String,
}

#[derive(Debug)]
pub struct PostingReference {
    pub source: Location,
    pub date: Option<NaiveDate>,
}

#[derive(Debug)]
pub struct Truncation {
    pub charges: Vec<PostingReference>,
    pub payment: PostingReference,
    pub accrued: i64,
    pub paid: i64,
}

impl Truncation {
    pub fn difference(&self) -> i64 {
        self.accrued - self.paid
    }
}

pub struct ResultRow {
    pub vendor: Vendor,
    pub category: Category,
    pub balance: i64,
    pub buckets: [i64; 4],
    pub reason: String,
    pub evidence: Vec<Evidence>,
    pub truncations: Vec<Truncation>,
}
