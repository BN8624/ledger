#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
// Outside Windows only the tests use the review engine.
#![cfg_attr(not(any(windows, test)), allow(dead_code))]

#[cfg(windows)]
mod desktop;
#[cfg(test)]
mod fixture;
mod import;
mod model;
mod output;
mod review;

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use model::{PostingReference, ResultRow};
use output::{Audit, Report};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

const MAX_FILE_MIB: usize = 64;
const MAX_FILE: usize = MAX_FILE_MIB * 1024 * 1024;
/// What to do when a ledger is over the limit. Old `.xls` files are uncompressed, and
/// the review only needs the accounts being checked.
const TOO_LARGE_HINT: &str =
    ".xls 파일이면 엑셀에서 .xlsx로 다시 저장하거나, 점검할 계정만 골라 원장을 내려받으세요.";

/// The current review. The window shows one review at a time and drops it as soon as
/// new files come in, so only the latest is kept; a large ledger can hold several
/// hundred MB.
#[derive(Clone, Default)]
struct App(Arc<Mutex<Option<Session>>>);

struct Session {
    id: String,
    report: Arc<Report>,
}

#[derive(Debug)]
struct ApiError(StatusCode, String);

impl ApiError {
    fn bad(error: impl std::fmt::Display) -> Self {
        Self(StatusCode::BAD_REQUEST, error.to_string())
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        eprintln!("{error}");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "원장 처리 중 오류가 발생했습니다.".into(),
        )
    }
}

#[derive(Serialize)]
struct ErrorBody {
    message: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.0,
            [(header::CACHE_CONTROL, "no-store")],
            Json(ErrorBody { message: self.1 }),
        )
            .into_response()
    }
}

type Api<T> = std::result::Result<T, ApiError>;

#[derive(Serialize)]
struct ReviewResponse<'a> {
    id: &'a str,
    company: &'a str,
    start: String,
    end: String,
    latest: Option<String>,
    coverage: &'a [String],
    zero: usize,
    rows: Vec<RowResponse<'a>>,
    unassigned: Vec<UnassignedResponse<'a>>,
    balances: Vec<AccountBalance<'a>>,
}

#[derive(Serialize)]
struct RowResponse<'a> {
    key: String,
    account: &'a str,
    account_code: &'a str,
    vendor_code: &'a str,
    name: &'a str,
    category: u8,
    balance: i64,
    buckets: [i64; 4],
    reason: &'a str,
    truncations: Vec<TruncationResponse<'a>>,
}

#[derive(Serialize)]
struct SourceResponse<'a> {
    date: Option<chrono::NaiveDate>,
    sheet: &'a str,
    row: usize,
}

fn posting_source<'a>(report: &'a Report, posting: &PostingReference) -> SourceResponse<'a> {
    SourceResponse {
        date: posting.date,
        sheet: report.source_sheet(posting),
        row: posting.source.row,
    }
}

#[derive(Serialize)]
struct TruncationResponse<'a> {
    accrued: i64,
    paid: i64,
    difference: i64,
    charges: Vec<SourceResponse<'a>>,
    payment: SourceResponse<'a>,
}

#[derive(Serialize)]
struct AccountBalance<'a> {
    account: &'a str,
    account_code: &'a str,
    amount: i64,
}

#[derive(Serialize)]
struct UnassignedResponse<'a> {
    account: &'a str,
    date: chrono::NaiveDate,
    name: &'a str,
    memo: &'a str,
    debit: i64,
    credit: i64,
    balance: i64,
    sheet: &'a str,
    row: usize,
}

fn show_report(id: &str, report: &Report) -> Response {
    let rows = report
        .rows
        .iter()
        .map(|row| RowResponse {
            key: row.vendor.key(),
            account: row.vendor.account.name(),
            account_code: row.vendor.account.key(),
            vendor_code: &row.vendor.code,
            name: &row.vendor.name,
            category: row.category as u8,
            balance: row.balance,
            buckets: row.buckets,
            reason: &row.reason,
            truncations: row
                .truncations
                .iter()
                .map(|entry| TruncationResponse {
                    accrued: entry.accrued,
                    paid: entry.paid,
                    difference: entry.difference(),
                    charges: entry
                        .charges
                        .iter()
                        .map(|posting| posting_source(report, posting))
                        .collect(),
                    payment: posting_source(report, &entry.payment),
                })
                .collect(),
        })
        .collect();
    let info = ReviewResponse {
        id,
        company: &report.company,
        start: report.period.start.to_string(),
        end: report.period.end.to_string(),
        latest: report.latest.map(|latest| latest.to_string()),
        coverage: &report.coverage,
        zero: report.zero,
        rows,
        unassigned: report
            .unassigned
            .iter()
            .map(|entry| {
                let tx = &entry.transaction;
                UnassignedResponse {
                    account: entry.account.name(),
                    date: tx.date,
                    name: &entry.name,
                    memo: &tx.memo,
                    debit: tx.debit,
                    credit: tx.credit,
                    balance: entry.balance,
                    sheet: report.source_sheet_name(tx.source),
                    row: tx.source.row,
                }
            })
            .collect(),
        balances: report
            .balances
            .iter()
            .map(|(account, &amount)| AccountBalance {
                account: account.name(),
                account_code: account.key(),
                amount,
            })
            .collect(),
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(info)).into_response()
}

async fn read_upload(mut form: Multipart) -> Result<[Vec<u8>; 2]> {
    let mut files = Vec::new();
    while let Some(field) = form
        .next_field()
        .await
        .context("업로드를 읽을 수 없습니다.")?
    {
        if field.name() != Some("files") {
            continue;
        }
        ensure!(files.len() < 2, "엑셀 파일 두 개를 넣으세요.");
        let bytes = field
            .bytes()
            .await
            .context("엑셀 파일을 읽을 수 없습니다.")?;
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_FILE,
            "엑셀 파일은 하나당 {MAX_FILE_MIB}MB 이하여야 합니다. {TOO_LARGE_HINT}"
        );
        files.push(bytes.to_vec());
    }
    files
        .try_into()
        .map_err(|_| anyhow::anyhow!("거래처별 초기이월과 계정별 원장을 넣으세요."))
}

async fn analyze(State(app): State<App>, form: Multipart) -> Api<Response> {
    let files = read_upload(form).await.map_err(ApiError::bad)?;
    // Free the previous review before reading the next one so two never share memory.
    let previous = app.0.lock().map_err(ApiError::internal)?.take();
    let report = tokio::task::spawn_blocking(move || {
        drop(previous);
        import::parse(files).map(Report::from)
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| ApiError::bad(format_args!("{e:#}")))?;
    let id = Uuid::new_v4().simple().to_string();
    let response = show_report(&id, &report);
    *app.0.lock().map_err(ApiError::internal)? = Some(Session {
        id,
        report: Arc::new(report),
    });
    Ok(response)
}

fn find_report(app: &App, id: &str) -> Api<Arc<Report>> {
    let session = app.0.lock().map_err(ApiError::internal)?;
    session
        .as_ref()
        .filter(|s| s.id == id)
        .map(|s| Arc::clone(&s.report))
        .ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                "검토 세션이 종료됐습니다. 엑셀을 다시 분석하세요.".into(),
            )
        })
}

#[derive(Deserialize)]
struct Selection {
    keys: Vec<String>,
}

fn selected<'a>(report: &'a Report, selection: &Selection) -> Api<Vec<&'a ResultRow>> {
    let keys: BTreeSet<_> = selection.keys.iter().map(String::as_str).collect();
    if keys.is_empty() || keys.len() > report.rows.len() {
        return Err(ApiError::bad("출력할 거래처원장을 선택하세요."));
    }
    let found: Vec<_> = report
        .rows
        .iter()
        .filter(|r| keys.contains(r.vendor.key().as_str()))
        .collect();
    if found.len() != keys.len() {
        return Err(ApiError::bad(
            "선택한 거래처원장을 현재 검토에서 찾을 수 없습니다.",
        ));
    }
    Ok(found)
}

fn audit_xlsx(report: &Report, group: &str) -> Api<(Vec<u8>, String)> {
    let audit = match group {
        "typed" => Audit::Typed,
        "anomaly" => Audit::Anomaly,
        _ => return Err(ApiError::bad("결과 엑셀 유형을 확인하세요.")),
    };
    let rows: Vec<_> = report
        .rows
        .iter()
        .filter(|r| audit.includes(r.category))
        .collect();
    let bytes = output::excel(report, &rows, Some(audit)).map_err(ApiError::internal)?;
    Ok((
        bytes,
        format!(
            "{}_{}.xlsx",
            audit.label(),
            report.period.end.format("%Y-%m")
        ),
    ))
}

fn ledger_xlsx(report: &Report, selection: &Selection) -> Api<(Vec<u8>, String)> {
    let chosen = selected(report, selection)?;
    let first = &chosen[0].vendor;
    let stem = if chosen.iter().all(|r| r.vendor.code == first.code) {
        let vendor: String = first
            .name
            .chars()
            .take(42)
            .map(|ch| {
                if ch.is_control()
                    || matches!(ch, '/' | '\\' | ':' | '"' | '<' | '>' | '|' | '?' | '*')
                {
                    '_'
                } else {
                    ch
                }
            })
            .collect();
        format!("{}_{}_거래처원장", first.code, vendor)
    } else if chosen.len() == report.rows.len() {
        "전체_거래처원장".into()
    } else {
        "선택_거래처원장".into()
    };
    let name = format!("{stem}_{}.xlsx", report.period.end.format("%Y-%m"));
    let bytes = output::excel(report, &chosen, None).map_err(ApiError::internal)?;
    Ok((bytes, name))
}

fn print_page(report: &Report, selection: &Selection) -> Api<String> {
    let chosen = selected(report, selection)?;
    Ok(output::print_html(report, &chosen))
}

#[derive(Serialize)]
struct LedgerDetail<'a> {
    key: String,
    account: &'a str,
    lines: Vec<output::Line<'a>>,
}

async fn ledger_detail(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(selection): Json<Selection>,
) -> Api<Response> {
    let report = find_report(&app, &id)?;
    let rows = selected(&report, &selection)?;
    if rows.iter().any(|r| r.vendor.code != rows[0].vendor.code) {
        return Err(ApiError::bad("한 거래처의 원장을 선택하세요."));
    }
    let details: Vec<_> = rows
        .into_iter()
        .map(|row| LedgerDetail {
            key: row.vendor.key(),
            account: row.vendor.account.name(),
            lines: output::ledger_lines(&row.vendor),
        })
        .collect();
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(details)).into_response())
}

async fn index() -> Html<String> {
    Html(
        include_str!("../web/index.html")
            .replace("__LEDGER_MAX_FILE_BYTES__", &MAX_FILE.to_string())
            .replace("__LEDGER_TOO_LARGE_HINT__", TOO_LARGE_HINT),
    )
}

async fn styles() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../web/app.css"),
    )
}

async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../web/app.js"),
    )
}

/// Requests from the app window. The desktop shell answers them in process;
/// saving and printing go through the window's native dialogs instead.
fn router(app: App) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.css", get(styles))
        .route("/app.js", get(script))
        .route(
            "/api/review",
            post(analyze).layer(DefaultBodyLimit::max(2 * MAX_FILE + 64 * 1024)),
        )
        .route("/api/review/{id}/detail", post(ledger_detail))
        .with_state(app)
}

#[cfg(windows)]
fn main() {
    if let Err(error) = desktop::run() {
        desktop::show_error(&format!("{error:#}"));
    }
}

/// The app is Windows-only; other platforms build it only to run the tests.
#[cfg(not(windows))]
fn main() {
    eprintln!("거래처 원장 대조는 Windows 전용 앱입니다.");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{self, OPENING, RECENT, TRUNCATED};
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use serde_json::Value;
    use tower::ServiceExt;

    const BOUNDARY: &str = "ledger-test-boundary";

    fn upload(files: &[&[u8]]) -> Request<Body> {
        let mut body = Vec::new();
        for (i, file) in files.iter().enumerate() {
            body.extend(
                format!(
                    "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"files\"; \
                     filename=\"{i}.xlsx\"\r\n\r\n"
                )
                .bytes(),
            );
            body.extend(*file);
            body.extend(b"\r\n");
        }
        body.extend(format!("--{BOUNDARY}--\r\n").bytes());
        // The app window addresses requests to its own scheme, not an HTTP host.
        Request::post("ledger://localhost/api/review")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(Body::from(body))
            .unwrap()
    }

    fn detail(id: &str, keys: &[&str]) -> Request<Body> {
        Request::post(format!("ledger://localhost/api/review/{id}/detail"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::json!({ "keys": keys }).to_string()))
            .unwrap()
    }

    fn selection(keys: &[&str]) -> Selection {
        Selection {
            keys: keys.iter().map(|key| key.to_string()).collect(),
        }
    }

    async fn send(app: &App, request: Request<Body>) -> (StatusCode, Value) {
        let response = router(app.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn analyzed(app: &App) -> Value {
        let [ledger, openings] = fixture::books("검증 거래처").unwrap();
        let (status, report) = send(app, upload(&[&openings, &ledger])).await;
        assert_eq!(status, StatusCode::OK);
        report
    }

    async fn session(app: &App) -> (String, Arc<Report>) {
        let id = analyzed(app).await["id"].as_str().unwrap().to_owned();
        let report = find_report(app, &id).unwrap();
        (id, report)
    }

    async fn error(app: &App, request: Request<Body>) -> (StatusCode, String) {
        let (status, body) = send(app, request).await;
        (status, body["message"].as_str().unwrap().to_owned())
    }

    fn rejected<T>(result: Api<T>) -> (StatusCode, String) {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(ApiError(status, message)) => (status, message),
        }
    }

    #[tokio::test]
    async fn review_lists_balances_unassigned_postings_and_truncations() {
        let app = App::default();
        let report = analyzed(&app).await;
        assert_eq!(report["company"], "출력검증");
        assert_eq!(report["start"], "2026-01-01");
        assert_eq!(report["end"], "2026-11-30");
        let rows: Vec<_> = report["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["key"].as_str().unwrap(),
                    row["category"].as_u64().unwrap(),
                    row["balance"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [(RECENT, 1, 1000), (OPENING, 3, 5000), (TRUNCATED, 4, 200)]
        );
        let truncation = &report["rows"][2]["truncations"][0];
        assert_eq!(truncation["difference"], 200);
        assert_eq!(truncation["charges"][0]["row"], 11);
        assert_eq!(truncation["payment"]["row"], 12);
        assert_eq!(report["unassigned"][0]["credit"], 100);
        assert_eq!(report["unassigned"][0]["row"], 10);
        assert_eq!(report["balances"][0]["amount"], 5000);
        assert_eq!(report["balances"][1]["amount"], 1100);
    }

    #[tokio::test]
    async fn vendor_detail_lists_ledger_lines() {
        let app = App::default();
        let (id, _) = session(&app).await;
        let (status, detail) = send(&app, detail(&id, &[RECENT])).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail[0]["account"], "공사미수금");
        let kinds: Vec<_> = detail[0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["transaction", "month", "cumulative"]);
        assert_eq!(detail[0]["lines"][0]["balance"], 1000);
    }

    #[tokio::test]
    async fn save_and_print_use_the_selected_ledgers() {
        let app = App::default();
        let (_, report) = session(&app).await;

        let (bytes, name) = ledger_xlsx(&report, &selection(&[RECENT])).unwrap();
        assert!(bytes.starts_with(b"PK"));
        assert_eq!(name, "000789_검증 거래처_거래처원장_2026-11.xlsx");
        let (_, name) = ledger_xlsx(&report, &selection(&[RECENT, OPENING])).unwrap();
        assert_eq!(name, "선택_거래처원장_2026-11.xlsx");

        // Each review workbook holds only its own group's vendor ledgers.
        let (bytes, name) = audit_xlsx(&report, "typed").unwrap();
        assert_eq!(name, "유형별 거래처원장_2026-11.xlsx");
        let typed = sheets(bytes);
        assert!(typed.contains(&"000789 112 검증 거래처".into()));
        assert!(!typed.contains(&"000456 112 절사 거래처".into()));
        let (bytes, name) = audit_xlsx(&report, "anomaly").unwrap();
        assert_eq!(name, "이상거래 거래처원장_2026-11.xlsx");
        let anomaly = sheets(bytes);
        assert!(anomaly.contains(&"000456 112 절사 거래처".into()));
        assert!(!anomaly.contains(&"000789 112 검증 거래처".into()));

        let html = print_page(&report, &selection(&[RECENT])).unwrap();
        assert!(html.contains("[000789] 검증 거래처"));
    }

    fn sheets(bytes: Vec<u8>) -> Vec<String> {
        use calamine::Reader;
        calamine::open_workbook_auto_from_rs(std::io::Cursor::new(bytes))
            .unwrap()
            .sheet_names()
    }

    #[tokio::test]
    async fn saves_and_prints_typed_and_anomaly_ledgers_together() {
        let app = App::default();
        let report = analyzed(&app).await;
        let report = find_report(&app, report["id"].as_str().unwrap()).unwrap();
        // The window sends every listed vendor: typed rows first, then anomalies.
        let every = selection(&[RECENT, OPENING, TRUNCATED]);

        let (bytes, name) = ledger_xlsx(&report, &every).unwrap();
        assert_eq!(name, "전체_거래처원장_2026-11.xlsx");
        assert_eq!(
            sheets(bytes),
            [
                "000789 112 검증 거래처",
                "000123 108 이월 거래처",
                "000456 112 절사 거래처",
            ]
        );
        let html = print_page(&report, &every).unwrap();
        for vendor in [
            "[000789] 검증 거래처",
            "[000123] 이월 거래처",
            "[000456] 절사 거래처",
        ] {
            assert!(html.contains(vendor), "{vendor}");
        }
    }

    #[tokio::test]
    #[ignore = "requires scripts/large-fixture.py output"]
    async fn large_upload_and_audit_workbook() -> anyhow::Result<()> {
        let app = App::default();
        let [ledger, opening] = fixture::large_books()?;
        let (status, report) = send(&app, upload(&[&ledger, &opening])).await;
        drop(ledger);
        drop(opening);
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["zero"], 1000);
        assert_eq!(report["rows"][0]["balance"], fixture::LARGE_BALANCE);
        let report = find_report(&app, report["id"].as_str().unwrap()).unwrap();
        let (bytes, name) = audit_xlsx(&report, "typed").unwrap();
        assert_eq!(name, "유형별 거래처원장_2026-11.xlsx");
        fixture::check_large_export(bytes)
    }

    #[tokio::test]
    async fn file_names_drop_characters_windows_forbids() {
        let app = App::default();
        let [ledger, openings] = fixture::books("A/B:C*?").unwrap();
        let (status, body) = send(&app, upload(&[&ledger, &openings])).await;
        assert_eq!(status, StatusCode::OK);
        let report = find_report(&app, body["id"].as_str().unwrap()).unwrap();
        let (_, name) = ledger_xlsx(&report, &selection(&[RECENT])).unwrap();
        assert_eq!(name, "000789_A_B_C___거래처원장_2026-11.xlsx");
    }

    #[tokio::test]
    async fn rejects_bad_uploads_and_selections() {
        let app = App::default();
        let bad = StatusCode::BAD_REQUEST;
        let [ledger, openings] = fixture::books("검증 거래처").unwrap();
        assert_eq!(
            error(&app, upload(&[&ledger])).await,
            (bad, "거래처별 초기이월과 계정별 원장을 넣으세요.".into())
        );
        assert_eq!(
            error(&app, upload(&[&ledger, &openings, &ledger])).await,
            (bad, "엑셀 파일 두 개를 넣으세요.".into())
        );
        assert_eq!(
            error(&app, upload(&[&ledger, &ledger])).await,
            (
                bad,
                "거래처별 초기이월과 계정별 원장을 하나씩 넣으세요.".into()
            )
        );

        let (id, report) = session(&app).await;
        assert_eq!(
            error(&app, detail(&id, &[RECENT, TRUNCATED])).await,
            (bad, "한 거래처의 원장을 선택하세요.".into())
        );
        assert_eq!(
            error(&app, detail("unknown", &[RECENT])).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            rejected(ledger_xlsx(&report, &selection(&[]))),
            (bad, "출력할 거래처원장을 선택하세요.".into())
        );
        assert_eq!(
            rejected(print_page(&report, &selection(&["112:999999"]))),
            (
                bad,
                "선택한 거래처원장을 현재 검토에서 찾을 수 없습니다.".into()
            )
        );
        assert_eq!(
            rejected(audit_xlsx(&report, "other")),
            (bad, "결과 엑셀 유형을 확인하세요.".into())
        );
    }

    #[tokio::test]
    async fn keeps_only_the_latest_review() {
        let app = App::default();
        let first = analyzed(&app).await["id"].as_str().unwrap().to_owned();
        let second = analyzed(&app).await["id"].as_str().unwrap().to_owned();
        assert!(find_report(&app, &first).is_err());
        assert!(find_report(&app, &second).is_ok());

        // New files replace the review on screen, so a failed upload still frees it.
        let [ledger, _] = fixture::books("검증 거래처").unwrap();
        let (status, _) = send(&app, upload(&[&ledger, &ledger])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(find_report(&app, &second).is_err());
    }

    #[tokio::test]
    async fn oversized_files_get_a_way_forward() {
        let app = App::default();
        let [ledger, _] = fixture::books("검증 거래처").unwrap();
        let oversized = vec![0; MAX_FILE + 1];
        let (status, message) = error(&app, upload(&[&ledger, &oversized])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            message,
            format!("엑셀 파일은 하나당 64MB 이하여야 합니다. {TOO_LARGE_HINT}")
        );

        let request = Request::get("ledger://localhost/")
            .body(Body::empty())
            .unwrap();
        let response = router(app).oneshot(request).await.unwrap();
        let html = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let html = std::str::from_utf8(&html).unwrap();
        assert!(html.contains(&format!("content=\"{MAX_FILE}\"")));
        assert!(html.contains(&format!("content=\"{TOO_LARGE_HINT}\"")));
        assert!(!html.contains("__LEDGER_"));
    }

    #[tokio::test]
    async fn serves_the_interface() {
        for (path, kind) in [
            ("/", "text/html"),
            ("/app.css", "text/css"),
            ("/app.js", "text/javascript"),
        ] {
            let request = Request::get(format!("ledger://localhost{path}"))
                .body(Body::empty())
                .unwrap();
            let response = router(App::default()).oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let content_type = response.headers()[header::CONTENT_TYPE].to_str().unwrap();
            assert!(content_type.starts_with(kind), "{path}: {content_type}");
        }
    }
}
