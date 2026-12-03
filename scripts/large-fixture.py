"""Create a compressed XLSX pair with a ledger close to the 64 MiB file limit."""

import random
import string
import sys
from pathlib import Path

from openpyxl import Workbook


def make_workbooks(folder):
    folder.mkdir(parents=True, exist_ok=True)
    pairs = 263_000
    vendors = 1000
    rng = random.Random(20261203)
    alphabet = string.ascii_letters + string.digits
    ledger = Workbook(write_only=True)
    sheet = ledger.create_sheet()
    sheet.append(["2026.01.01 ~ 2026.12.31"])
    sheet.append(["회사명 : 대용량검증", None, None, None, None, None, "계정과목 : [108]외상매출금"])
    sheet.append(["날짜", "적요", "코드", "거래처", "차변", "대변", "잔액"])
    sheet.append([None, "전기이월", None, None, None, None, 0])
    for i in range(pairs):
        vendor = i % vendors + 1
        month = 1 + i * 11 // pairs
        day = f"{month:02}-10"
        memo = "납품 주문 " + "".join(rng.choices(alphabet, k=235))
        amount = 1000 + (i % 717) * 100
        code = f"{vendor:06}"
        name = f"검증 거래처 {vendor:04}"
        sheet.append([day, memo, code, name, amount, None, amount])
        sheet.append([day, "입금", code, name, None, amount, 0])
    sheet.append(["11-29", "마감월 거래", "001001", "마감월 검증 거래처", 125000, None, 125000])
    path = folder / "ledger.xlsx"
    ledger.save(path)
    ledger.close()

    opening = Workbook(write_only=True)
    sheet = opening.create_sheet()
    sheet.append(["회사명 : 대용량검증", None, "년도 : 2026년"])
    sheet.append(["코드", "거래처명", "코드", "계정과목", "금액"])
    opening.save(folder / "opening.xlsx")
    opening.close()

    size = path.stat().st_size / 2**20
    assert 60 < size <= 64, size
    print(f"{2 * pairs + 1:,} postings, {size:.2f} MiB")


if __name__ == "__main__":
    make_workbooks(Path(sys.argv[1]))
