#![cfg_attr(
    all(windows, feature = "windows-desktop", not(test)),
    windows_subsystem = "windows"
)]

#[cfg(all(windows, feature = "windows-desktop"))]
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
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use model::{Category, PostingReference, ResultRow};
use output::Report;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

const MAX_FILE: usize = 24 * 1024 * 1024;
const MAX_SESSIONS: usize = 6;

#[derive(Clone, Default)]
struct App(Arc<Mutex<VecDeque<Session>>>);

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
            "엑셀 파일은 하나당 24MB 이하여야 합니다."
        );
        files.push(bytes.to_vec());
    }
    files
        .try_into()
        .map_err(|_| anyhow::anyhow!("거래처별 초기이월과 계정별 원장을 넣으세요."))
}

async fn analyze(State(app): State<App>, form: Multipart) -> Api<Response> {
    let files = read_upload(form).await.map_err(ApiError::bad)?;
    let report = tokio::task::spawn_blocking(move || import::parse(files).map(Report::from))
        .await
        .map_err(ApiError::internal)?
        .map_err(|e| ApiError::bad(format_args!("{e:#}")))?;
    let id = Uuid::new_v4().simple().to_string();
    let response = show_report(&id, &report);
    let mut sessions = app.0.lock().map_err(ApiError::internal)?;
    sessions.push_back(Session {
        id,
        report: Arc::new(report),
    });
    if sessions.len() > MAX_SESSIONS {
        sessions.pop_front();
    }
    Ok(response)
}

fn find_report(app: &App, id: &str) -> Api<Arc<Report>> {
    let sessions = app.0.lock().map_err(ApiError::internal)?;
    sessions
        .iter()
        .find(|s| s.id == id)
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

fn encoded_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len() * 3);
    use std::fmt::Write as _;
    for b in name.as_bytes().iter().copied() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn download(bytes: Vec<u8>, name: &str) -> Api<Response> {
    let disposition = HeaderValue::from_str(&format!(
        "attachment; filename=\"vendor-ledgers.xlsx\"; filename*=UTF-8''{}",
        encoded_filename(name)
    ))
    .map_err(ApiError::internal)?;
    Response::builder()
        .header(
            header::CONTENT_TYPE,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        )
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_DISPOSITION, disposition)
        .body(Body::from(bytes))
        .map_err(ApiError::internal)
}

fn audit_xlsx(report: &Report, group: &str) -> Api<(Vec<u8>, String)> {
    let (anomaly, label) = match group {
        "typed" => (false, "유형별 거래처원장"),
        "anomaly" => (true, "이상거래 거래처원장"),
        _ => return Err(ApiError::bad("결과 엑셀 유형을 확인하세요.")),
    };
    let rows: Vec<_> = report
        .rows
        .iter()
        .filter(|r| (r.category == Category::Review) == anomaly)
        .collect();
    let bytes = output::excel(report, &rows, Some(label)).map_err(ApiError::internal)?;
    Ok((
        bytes,
        format!("{label}_{}.xlsx", report.period.end.format("%Y-%m")),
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

async fn audit_workbook(
    State(app): State<App>,
    Path((id, group)): Path<(String, String)>,
) -> Api<Response> {
    let report = find_report(&app, &id)?;
    let (bytes, name) = tokio::task::spawn_blocking(move || audit_xlsx(&report, &group))
        .await
        .map_err(ApiError::internal)??;
    download(bytes, &name)
}

async fn ledger_workbook(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(selection): Json<Selection>,
) -> Api<Response> {
    let report = find_report(&app, &id)?;
    let (bytes, name) = tokio::task::spawn_blocking(move || ledger_xlsx(&report, &selection))
        .await
        .map_err(ApiError::internal)??;
    download(bytes, &name)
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

async fn print_ledgers(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(selection): Json<Selection>,
) -> Api<Response> {
    let report = find_report(&app, &id)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Html(print_page(&report, &selection)?),
    )
        .into_response())
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../web/index.html"))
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

#[cfg(not(all(windows, feature = "windows-desktop")))]
fn open_browser(url: &str) -> std::io::Result<()> {
    use std::process::Command;

    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = Command::new("xdg-open");

    let mut child = command.arg(url).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn router(app: App) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.css", get(styles))
        .route("/app.js", get(script))
        .route(
            "/api/review",
            post(analyze).layer(DefaultBodyLimit::max(2 * MAX_FILE + 64 * 1024)),
        )
        .route("/api/review/{id}/workbook/{group}", get(audit_workbook))
        .route("/api/review/{id}/ledgers", post(ledger_workbook))
        .route("/api/review/{id}/print", post(print_ledgers))
        .route("/api/review/{id}/detail", post(ledger_detail))
        .with_state(app)
}

#[cfg(not(all(windows, feature = "windows-desktop")))]
#[tokio::main]
async fn main() -> Result<()> {
    use std::net::SocketAddr;
    let launch = std::env::args_os().skip(1).any(|arg| arg == "--open");
    let default_addr = if launch {
        "127.0.0.1:0"
    } else {
        "127.0.0.1:3000"
    };
    let addr: SocketAddr = std::env::var("LEDGER_BIND")
        .unwrap_or_else(|_| default_addr.into())
        .parse()
        .context("LEDGER_BIND 주소 형식이 올바르지 않습니다.")?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("{addr} 주소에서 앱을 시작할 수 없습니다."))?;
    let mut browser_addr = listener.local_addr()?;
    if browser_addr.ip().is_unspecified() {
        browser_addr.set_ip(if browser_addr.is_ipv4() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        });
    }
    let url = format!("http://{browser_addr}");
    println!("거래처 원장 대조 앱 · {url}");
    if launch && let Err(err) = open_browser(&url) {
        eprintln!("브라우저를 열 수 없습니다. {url} 주소에 접속하세요. ({err})");
    }
    axum::serve(listener, router(App::default())).await?;
    Ok(())
}

#[cfg(all(windows, feature = "windows-desktop"))]
fn main() {
    if let Err(error) = desktop::run() {
        desktop::show_error(&format!("{error:#}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{self, OPENING, RECENT, TRUNCATED};
    use axum::{body::to_bytes, http::Request};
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
        Request::post("/api/review")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(Body::from(body))
            .unwrap()
    }

    fn select(path: String, keys: &[&str]) -> Request<Body> {
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::json!({ "keys": keys }).to_string()))
            .unwrap()
    }

    async fn send(app: &App, request: Request<Body>) -> (StatusCode, Response) {
        let response = router(app.clone()).oneshot(request).await.unwrap();
        (response.status(), response)
    }

    async fn body(response: Response) -> Vec<u8> {
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec()
    }

    async fn json(response: Response) -> Value {
        serde_json::from_slice(&body(response).await).unwrap()
    }

    async fn analyzed(app: &App) -> Value {
        let [ledger, openings] = fixture::books("검증 거래처").unwrap();
        let (status, response) = send(app, upload(&[&openings, &ledger])).await;
        assert_eq!(status, StatusCode::OK);
        json(response).await
    }

    async fn error(app: &App, request: Request<Body>) -> (StatusCode, String) {
        let (status, response) = send(app, request).await;
        let message = json(response).await["message"].as_str().unwrap().to_owned();
        (status, message)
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
    async fn downloads_details_and_print_use_the_session() {
        let app = App::default();
        let id = analyzed(&app).await["id"].as_str().unwrap().to_owned();
        let base = format!("/api/review/{id}");

        let (status, response) = send(&app, select(format!("{base}/ledgers"), &[RECENT])).await;
        assert_eq!(status, StatusCode::OK);
        let disposition = response.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap();
        assert!(disposition.ends_with(&format!(
            "filename*=UTF-8''{}",
            encoded_filename("000789_검증 거래처_거래처원장_2026-11.xlsx")
        )));
        assert!(body(response).await.starts_with(b"PK"));

        let (status, response) =
            send(&app, select(format!("{base}/ledgers"), &[RECENT, OPENING])).await;
        assert_eq!(status, StatusCode::OK);
        let disposition = response.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap();
        assert!(disposition.contains(&encoded_filename("선택_거래처원장_2026-11.xlsx")));

        let (status, response) = send(&app, select(format!("{base}/detail"), &[RECENT])).await;
        assert_eq!(status, StatusCode::OK);
        let detail = json(response).await;
        assert_eq!(detail[0]["account"], "공사미수금");
        let kinds: Vec<_> = detail[0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["transaction", "month", "cumulative"]);

        let (status, response) = send(&app, select(format!("{base}/print"), &[RECENT])).await;
        assert_eq!(status, StatusCode::OK);
        let html = String::from_utf8(body(response).await).unwrap();
        assert!(html.contains("[000789] 검증 거래처"));

        for group in ["typed", "anomaly"] {
            let request = Request::get(format!("{base}/workbook/{group}"))
                .body(Body::empty())
                .unwrap();
            let (status, response) = send(&app, request).await;
            assert_eq!(status, StatusCode::OK, "{group}");
            assert!(body(response).await.starts_with(b"PK"));
        }
    }

    #[tokio::test]
    async fn rejects_bad_uploads_and_selections() {
        let app = App::default();
        let [ledger, openings] = fixture::books("검증 거래처").unwrap();
        assert_eq!(
            error(&app, upload(&[&ledger])).await,
            (
                StatusCode::BAD_REQUEST,
                "거래처별 초기이월과 계정별 원장을 넣으세요.".into()
            )
        );
        assert_eq!(
            error(&app, upload(&[&ledger, &openings, &ledger])).await,
            (
                StatusCode::BAD_REQUEST,
                "엑셀 파일 두 개를 넣으세요.".into()
            )
        );
        assert_eq!(
            error(&app, upload(&[&ledger, &ledger])).await,
            (
                StatusCode::BAD_REQUEST,
                "거래처별 초기이월과 계정별 원장을 하나씩 넣으세요.".into()
            )
        );

        let id = analyzed(&app).await["id"].as_str().unwrap().to_owned();
        let base = format!("/api/review/{id}");
        let bad = StatusCode::BAD_REQUEST;
        assert_eq!(
            error(&app, select(format!("{base}/ledgers"), &[])).await,
            (bad, "출력할 거래처원장을 선택하세요.".into())
        );
        assert_eq!(
            error(&app, select(format!("{base}/print"), &["112:999999"])).await,
            (
                bad,
                "선택한 거래처원장을 현재 검토에서 찾을 수 없습니다.".into()
            )
        );
        assert_eq!(
            error(&app, select(format!("{base}/detail"), &[RECENT, TRUNCATED])).await,
            (bad, "한 거래처의 원장을 선택하세요.".into())
        );
        let request = Request::get(format!("{base}/workbook/other"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            error(&app, request).await,
            (bad, "결과 엑셀 유형을 확인하세요.".into())
        );
        assert_eq!(
            error(&app, select("/api/review/unknown/print".into(), &[RECENT]))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn keeps_only_the_most_recent_sessions() {
        let app = App::default();
        let mut ids = Vec::new();
        for _ in 0..=MAX_SESSIONS {
            ids.push(analyzed(&app).await["id"].as_str().unwrap().to_owned());
        }
        let status = |id: &str| {
            let request = select(format!("/api/review/{id}/detail"), &[RECENT]);
            let app = app.clone();
            async move { send(&app, request).await.0 }
        };
        assert_eq!(status(&ids[0]).await, StatusCode::NOT_FOUND);
        assert_eq!(status(&ids[1]).await, StatusCode::OK);
        assert_eq!(status(&ids[MAX_SESSIONS]).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn serves_the_interface() {
        let app = App::default();
        for (path, kind) in [
            ("/", "text/html"),
            ("/app.css", "text/css"),
            ("/app.js", "text/javascript"),
        ] {
            let (status, response) =
                send(&app, Request::get(path).body(Body::empty()).unwrap()).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            let content_type = response.headers()[header::CONTENT_TYPE].to_str().unwrap();
            assert!(content_type.starts_with(kind), "{path}: {content_type}");
        }
    }

    #[test]
    fn download_names_are_percent_encoded() {
        assert_eq!(encoded_filename("a-b_c.xlsx"), "a-b_c.xlsx");
        assert_eq!(encoded_filename("원장 1"), "%EC%9B%90%EC%9E%A5%201");
        assert_eq!(encoded_filename("a\"b;c"), "a%22b%3Bc");
    }
}
