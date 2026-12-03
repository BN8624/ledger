"""Exercise the packaged app's ledger engine using synthetic inputs."""
import io
import json
import sys
from pathlib import Path
from urllib.request import Request, urlopen

import openpyxl


def fixture(root):
    ledger = root / "ledger.xlsx"
    opening = root / "opening.xlsx"
    book = openpyxl.Workbook()
    sheet = book.active
    sheet.append(["2026.01.01 ~ 2026.12.31"])
    sheet.append(["회사명 : 설치검증", None, None, None, None, None, "계정과목 : [112]공사미수금"])
    sheet.append(["날짜", "적요", "코드", "거래처", "차변", "대변", "잔액"])
    sheet.append([None, "전기이월", None, None, None, None, 0])
    sheet.append(["11-30", "검증용 거래", "000789", "검증 거래처", 1000, None, 1000])
    sheet.append(["11-30", "코드 없는 전표", None, None, None, 100, 900])
    sheet.append(["11-30", "절사 검증용 거래", "000456", "절사 거래처", 750200, None, 751100])
    sheet.append(["11-30", "절사 검증용 정산", "000456", "절사 거래처", None, 750000, 1100])
    book.save(ledger)
    book = openpyxl.Workbook()
    sheet = book.active
    sheet.append(["회사명 : 설치검증", None, "년도 : 2026년"])
    sheet.append(["코드", "거래처명", "코드", "계정과목", "금액"])
    book.save(opening)
    return ledger, opening


def analyze(url, ledger, opening):
    boundary = "ledger-install-check-4bd312"
    body = bytearray()
    for name, value in (("files", opening), ("files", ledger)):
        body.extend(f"--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"".encode())
        if isinstance(value, Path):
            body.extend(f'; filename="{value.name}"\r\n\r\n'.encode())
            body.extend(value.read_bytes())
        else:
            body.extend(f"\r\n\r\n{value}".encode())
        body.extend(b"\r\n")
    body.extend(f"--{boundary}--\r\n".encode())
    request = Request(url + "api/review", data=bytes(body), headers={
        "Content-Type": f"multipart/form-data; boundary={boundary}"
    })
    with urlopen(request, timeout=15) as response:
        return json.load(response)


def verify_desktop(url, endpoint, files):
    from playwright.sync_api import sync_playwright

    with sync_playwright() as playwright:
        browser = playwright.chromium.connect_over_cdp(endpoint, timeout=15000)
        page = next(page for context in browser.contexts for page in context.pages if page.url == url)
        width, height = page.evaluate("[window.innerWidth, window.innerHeight]")
        assert 365 <= width <= 520 and 315 <= height <= 450, (width, height)
        page.locator("#files").set_input_files(files)
        page.locator("#analyze-button").click()
        page.locator("#results").wait_for(state="visible")
        page.wait_for_function("width => window.innerWidth > width + 100", arg=width)
        page.get_by_role("button", name="이상거래 1", exact=True).click()
        page.get_by_role("button", name="절사 차액 확인 1건").click()
        assert "200원" in page.locator("#vendors").inner_text()
        page.get_by_role("button", name="절사 거래처 원장 열기").click()
        page.locator("#ledger-table").wait_for(state="visible")
        page.get_by_role("button", name="닫기").click()
        page.locator("#change-files").click()
        page.locator("#review-form").wait_for(state="visible")
        page.wait_for_function("width => window.innerWidth <= width + 5", arg=width)
    print("Verified compact startup, expanded results, the truncation tab, and return to file intake.")


def main():
    url = sys.argv[1]
    files = fixture(Path(sys.argv[2]))
    result = analyze(url, *files)
    assert result["end"] == "2026-11-30"
    assert [(row["key"], row["balance"]) for row in result["rows"]] == [("112:000789", 1000), ("112:000456", 200)]
    truncated = result["rows"][1]
    entry, = truncated["truncations"]
    assert truncated["category"] == 4 and entry["difference"] == 200
    assert entry["charges"][0]["row"] == 7 and entry["payment"]["row"] == 8
    assert [(row["account_code"], row["amount"]) for row in result["balances"]] == [("112", 1100)]
    posting, = result["unassigned"]
    assert posting["account"] == "공사미수금" and posting["credit"] == 100 and posting["row"] == 6
    selection = json.dumps({"keys": ["112:000789"]}).encode()
    headers = {"Content-Type": "application/json"}
    base = url + f"api/review/{result['id']}/"
    with urlopen(Request(base + "ledgers", data=selection, headers=headers), timeout=15) as response:
        book = openpyxl.load_workbook(io.BytesIO(response.read()))
    assert len(book.sheetnames) == 1 and book.active["E10"].value == 1000
    book.close()
    with urlopen(Request(base + "detail", data=selection, headers=headers), timeout=15) as response:
        ledger_details, = json.load(response)
    assert ledger_details["account"] == "공사미수금"
    assert [row["kind"] for row in ledger_details["lines"]] == ["transaction", "month", "cumulative"]
    assert ledger_details["lines"][0]["balance"] == 1000
    with urlopen(Request(base + "print", data=selection, headers=headers), timeout=15) as response:
        html = response.read().decode()
    assert html.count("<section>") == 1 and "검증 거래처" in html and "A4 portrait" in html
    with urlopen(base + "workbook/anomaly", timeout=15) as response:
        book = openpyxl.load_workbook(io.BytesIO(response.read()))
    codes = book["코드_없는_전표"]
    assert codes["F2"].value == 100 and codes["G2"].value == 900 and codes["H2"].hyperlink
    differences = book["절사_차액"]
    assert [differences[cell].value for cell in ("D2", "E2", "F2")] == [750200, 750000, 200]
    assert differences["G2"].hyperlink and differences["H2"].hyperlink
    book.close()
    print("Verified the new account, separate code-less posting, vendor ledger, Excel and print content.")
    if len(sys.argv) > 3:
        verify_desktop(url, sys.argv[3], files)


if __name__ == "__main__":
    main()
