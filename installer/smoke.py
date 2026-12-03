"""Exercise an installed copy using only synthetic ledgers."""
import json
import sys
import time
from pathlib import Path
from urllib.request import urlopen

import openpyxl
from pywinauto import Desktop
from websocket import create_connection


def until(condition, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = condition()
        if value:
            return value
        time.sleep(0.25)
    raise AssertionError("Timed out waiting for the desktop action.")


def target_url(predicate):
    with urlopen("http://127.0.0.1:9239/json/list", timeout=2) as response:
        return next(
            (page["webSocketDebuggerUrl"] for page in json.load(response) if predicate(page)),
            None,
        )


class Page:
    def __init__(self, url):
        self.ws = create_connection(url, timeout=10, suppress_origin=True)
        self.number = 0

    def command(self, method, **params):
        self.number += 1
        self.ws.send(json.dumps({"id": self.number, "method": method, "params": params}))
        while True:
            response = json.loads(self.ws.recv())
            if response.get("id") != self.number:
                continue
            assert "error" not in response, response
            return response["result"]

    def evaluate(self, expression):
        result = self.command("Runtime.evaluate", expression=expression, returnByValue=True)
        assert "exceptionDetails" not in result, result.get("exceptionDetails")
        return result["result"].get("value")

    def upload(self, selector, path):
        root = self.command("DOM.getDocument")["root"]["nodeId"]
        element = self.command("DOM.querySelector", nodeId=root, selector=selector)["nodeId"]
        self.command("DOM.setFileInputFiles", nodeId=element, files=[str(path)])

    def close(self):
        self.ws.close()


def fixture(root):
    ledger = root / "ledger.xlsx"
    opening = root / "opening.xlsx"
    book = openpyxl.Workbook()
    sheet = book.active
    sheet.append(["2026.01.01 ~ 2026.12.31"])
    sheet.append(["회사명 : 설치검증", None, None, None, None, None, "계정과목 : [108]외상매출금"])
    sheet.append(["날짜", "적요", "코드", "거래처", "차변", "대변", "잔액"])
    sheet.append([None, "전기이월", None, None, None, None, 0])
    sheet.append(["11-30", "검증용 거래", "000789", "검증 거래처", 1000, None, 1000])
    book.save(ledger)
    book = openpyxl.Workbook()
    sheet = book.active
    sheet.append(["회사명 : 설치검증", None, "년도 : 2026년"])
    sheet.append(["코드", "거래처명", "코드", "계정과목", "금액"])
    book.save(opening)
    return ledger, opening


def main():
    pid = int(sys.argv[1])
    workdir = Path(sys.argv[2])
    url = until(lambda: target_url(lambda p: p["url"].endswith("/") and "127.0.0.1:" in p["url"]))
    page = Page(url)
    try:
        assert page.evaluate("window.ledgerDesktop === true && typeof window.ipc.postMessage === 'function'")
        ledger, opening = fixture(workdir)
        page.upload("#ledger", ledger)
        page.upload("#openings", opening)
        page.evaluate("""
          document.getElementById('year').value = '2026';
          document.getElementById('month').value = '11';
          document.getElementById('analyze-button').click();
        """)
        until(lambda: page.evaluate(
            "!document.getElementById('results').hidden && document.querySelectorAll('#vendors tr').length === 1"
        ))

        output = workdir / "saved-ledger.xlsx"
        page.evaluate("document.getElementById('batch-excel').click()")
        dialog = Desktop(backend="uia").window(title="거래처원장 저장", process=pid)
        dialog.wait("visible", timeout=20)
        field = dialog.child_window(auto_id="1001", control_type="Edit")
        field.set_edit_text(str(output))
        dialog.child_window(auto_id="1", control_type="Button").invoke()
        until(output.is_file)
        book = openpyxl.load_workbook(output)
        assert len(book.sheetnames) == 1 and book.active["E10"].value == 1000
        book.close()

        page.evaluate("document.getElementById('batch-print').click()")
        print_page = Page(until(lambda: target_url(lambda p: "/desktop/print/" in p["url"])))
        try:
            until(lambda: print_page.evaluate(
                "document.querySelectorAll('main section').length === 1"
                " && document.querySelector('main').textContent.includes('검증 거래처')"
            ))
        finally:
            print_page.close()
        print("Installed app saved a vendor-only workbook and opened its print window.")
    finally:
        page.close()


if __name__ == "__main__":
    main()
