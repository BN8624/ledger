//! Synthetic ledger and opening-balance workbooks shared by tests.
//!
//! Account 108 has one vendor whose opening balance is untouched (기초이월 그대로).
//! Account 112 has a vendor with a November charge (마감월 발생분), a vendor whose
//! payment truncated the charge below 1,000 won (이상거래), and one posting without
//! a vendor code.

use rust_xlsxwriter::{Workbook, XlsxError};

pub const RECENT: &str = "112:000789";
pub const TRUNCATED: &str = "112:000456";
pub const OPENING: &str = "108:000123";
pub const LARGE_NAME: &str = "마감월 검증 거래처";
pub const LARGE_BALANCE: i64 = 125_000;
/// The only vendor with a balance, so the full export is named after it.
pub const LARGE_EXPORT: &str = "001001_마감월 검증 거래처_거래처원장_2026-11.xlsx";

pub fn large_books() -> anyhow::Result<[Vec<u8>; 2]> {
    let folder = std::path::PathBuf::from(
        std::env::var_os("LEDGER_LARGE_FIXTURE")
            .expect("set LEDGER_LARGE_FIXTURE to the fixture directory"),
    );
    let ledger = std::fs::read(folder.join("ledger.xlsx"))?;
    let opening = std::fs::read(folder.join("opening.xlsx"))?;
    anyhow::ensure!((60 * 1024 * 1024..=crate::MAX_FILE).contains(&ledger.len()));
    Ok([ledger, opening])
}

pub fn check_large_export(bytes: Vec<u8>) -> anyhow::Result<()> {
    use calamine::{Reader, open_workbook_auto_from_rs};

    let mut workbook = open_workbook_auto_from_rs(std::io::Cursor::new(bytes))?;
    let vendor = format!("001001 108 {LARGE_NAME}");
    let sheet = workbook.worksheet_range(&vendor)?;
    assert_eq!(
        sheet.get_value((9, 4)),
        Some(&calamine::Data::Float(LARGE_BALANCE as f64))
    );
    Ok(())
}

pub fn books(recent_name: &str) -> Result<[Vec<u8>; 2], XlsxError> {
    let header = ["날짜", "적요", "코드", "거래처", "차변", "대변", "잔액"];
    let mut ledger = Workbook::new();
    let sheet = ledger.add_worksheet();
    sheet.write_string(0, 0, "2026.01.01 ~ 2026.12.31")?;
    sheet.write_string(1, 0, "회사명 : 출력검증")?;
    sheet.write_string(1, 6, "계정과목 : [108]외상매출금")?;
    sheet.write_row(2, 0, header)?;
    sheet.write_string(3, 1, "전기이월")?;
    sheet.write_number(3, 4, 5000)?;
    sheet.write_number(3, 6, 5000)?;
    sheet.write_string(5, 6, "계정과목 : [112]공사미수금")?;
    sheet.write_row(6, 0, header)?;
    sheet.write_string(7, 1, "전기이월")?;
    sheet.write_number(7, 6, 0)?;
    sheet.write_row(8, 0, ["11-30", "검증용 거래", "000789", recent_name])?;
    sheet.write_number(8, 4, 1000)?;
    sheet.write_number(8, 6, 1000)?;
    sheet.write_row(9, 0, ["11-30", "코드 없는 전표"])?;
    sheet.write_number(9, 5, 100)?;
    sheet.write_number(9, 6, 900)?;
    sheet.write_row(
        10,
        0,
        ["11-30", "절사 검증용 거래", "000456", "절사 거래처"],
    )?;
    sheet.write_number(10, 4, 750_200)?;
    sheet.write_number(10, 6, 751_100)?;
    sheet.write_row(
        11,
        0,
        ["11-30", "절사 검증용 정산", "000456", "절사 거래처"],
    )?;
    sheet.write_number(11, 5, 750_000)?;
    sheet.write_number(11, 6, 1100)?;

    let mut openings = Workbook::new();
    let sheet = openings.add_worksheet();
    sheet.write_string(0, 0, "회사명 : 출력검증")?;
    sheet.write_string(0, 2, "년도 : 2026년")?;
    sheet.write_row(1, 0, ["코드", "거래처명", "코드", "계정과목", "금액"])?;
    sheet.write_row(2, 0, ["000123", "이월 거래처", "10800", "외상매출금"])?;
    sheet.write_number(2, 4, 5000)?;

    Ok([ledger.save_to_buffer()?, openings.save_to_buffer()?])
}
