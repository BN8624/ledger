use super::{ApiError, App, Selection, audit_xlsx, find_report, ledger_xlsx, print_page, router};
use anyhow::{Context, Result};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{self, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tao::{
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    monitor::MonitorHandle,
    platform::windows::{MonitorHandleExtWindows, WindowBuilderExtWindows, WindowExtWindows},
    window::{Window, WindowBuilder},
};
use tower::ServiceExt;
use uuid::Uuid;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER, ICoreWebView2_16,
};
use windows::{
    Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::{
            GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        },
        UI::WindowsAndMessaging::{GetCursorPos, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos},
    },
    core::Interface,
};
use wry::{
    NewWindowResponse, PageLoadEvent, RequestAsyncResponder, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
};

const APP_TITLE: &str = "거래처 원장 대조";
const SCHEME: &str = "ledger";
const INTAKE_SIZE: LogicalSize<f64> = LogicalSize::new(460.0, 406.0);

#[derive(Deserialize)]
struct Request {
    request_id: u32,
    id: String,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum Action {
    SaveAudit { group: String },
    SaveLedgers { keys: Vec<String> },
    Print { keys: Vec<String> },
}

enum Prepared {
    Save(Vec<u8>, String),
    Print(String),
}

enum DesktopEvent {
    Request(Request),
    Prepared(u32, Result<Prepared, ApiError>),
    Saved(u32, std::io::Result<()>),
    Print(String),
    Screen(Screen),
    #[cfg(test)]
    WindowLoaded,
    #[cfg(test)]
    PrintRendered(bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Intake,
    Results,
}

fn work_area(monitor: &MonitorHandle) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    unsafe { GetMonitorInfoW(HMONITOR(monitor.hmonitor() as _), &mut info) }
        .as_bool()
        .then_some(info.rcWork)
}

fn cursor_monitor(target: &EventLoopWindowTarget<DesktopEvent>) -> Option<MonitorHandle> {
    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor) }.ok()?;
    let active = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    target
        .available_monitors()
        .find(|monitor| monitor.hmonitor() == active.0 as isize)
}

fn resize_for_screen(window: &Window, screen: Screen) {
    if window.is_maximized() {
        if screen == Screen::Results {
            return;
        }
        window.set_maximized(false);
    }
    let Some(monitor) = window
        .current_monitor()
        .or_else(|| window.primary_monitor())
    else {
        return;
    };
    let Some(area) = work_area(&monitor) else {
        return;
    };
    let scale = window.scale_factor();
    let inner = window.inner_size();
    let outer = window.outer_size();
    let requested = match screen {
        Screen::Intake => INTAKE_SIZE,
        Screen::Results => LogicalSize::new(1240.0, 840.0),
    };
    let physical: PhysicalSize<u32> = requested.to_physical(scale);
    let border_x = outer.width.saturating_sub(inner.width) as i32;
    let border_y = outer.height.saturating_sub(inner.height) as i32;
    let margin = (14.0 * scale).round() as i32;
    let work_width = area.right - area.left;
    let work_height = area.bottom - area.top;
    let width = (physical.width as i32 + border_x).min(work_width - 2 * margin);
    let height = (physical.height as i32 + border_y).min(work_height - 2 * margin);
    let (x, y) = match screen {
        Screen::Intake => (area.right - margin - width, area.top + margin),
        Screen::Results => (
            area.left + (work_width - width) / 2,
            area.top + (work_height - height) / 2,
        ),
    };
    let _ = unsafe {
        SetWindowPos(
            HWND(window.hwnd() as _),
            None,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    };
}

/// The app window loads `ledger://localhost/…`. WebView2 shows it as
/// `http://ledger.localhost/…`, but wry intercepts those requests inside the window
/// and hands them to [`Protocol`], so no network port is ever opened.
fn load_url(path: &str) -> String {
    format!("{SCHEME}://localhost{path}")
}

fn page_url(path: &str) -> String {
    format!("http://{SCHEME}.localhost{path}")
}

/// Answers the window's requests with the app's router on the background runtime.
#[derive(Clone)]
struct Protocol {
    router: Router,
    runtime: tokio::runtime::Handle,
}

impl Protocol {
    fn answer(&self, request: http::Request<Vec<u8>>, responder: RequestAsyncResponder) {
        let router = self.router.clone();
        self.runtime.spawn(async move {
            let line = format!("{} {}", request.method(), request.uri().path());
            let response = match router.oneshot(request.map(Body::from)).await {
                Ok(response) => response,
                Err(never) => match never {},
            };
            let (parts, body) = response.into_parts();
            let response = match to_bytes(body, usize::MAX).await {
                Ok(bytes) => http::Response::from_parts(parts, bytes.to_vec()),
                Err(error) => {
                    status(&format!("{line} failed: {error}"));
                    let mut failed = http::Response::new(Vec::new());
                    *failed.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                    failed
                }
            };
            status(&format!("{line} {}", response.status().as_u16()));
            responder.respond(response);
        });
    }
}

struct PrintWindow {
    webview: WebView,
    window: Window,
    token: String,
}

#[derive(Clone, Default)]
struct Preview(Arc<Mutex<Option<(String, String)>>>);

impl Preview {
    fn put(&self, token: String, html: String) {
        *self.0.lock().unwrap() = Some((token, html));
    }

    fn clear(&self) {
        self.0.lock().unwrap().take();
    }
}

async fn preview_page(State(preview): State<Preview>, Path(token): Path<String>) -> Response {
    match preview.0.lock().unwrap().as_ref() {
        Some((key, html)) if key == &token => {
            ([(header::CACHE_CONTROL, "no-store")], Html(html.clone())).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn prepare(app: &App, request: Request) -> Result<Prepared, ApiError> {
    let report = find_report(app, &request.id)?;
    match request.action {
        Action::SaveAudit { group } => {
            let (bytes, name) = audit_xlsx(&report, &group)?;
            Ok(Prepared::Save(bytes, name))
        }
        Action::SaveLedgers { keys } => {
            let (bytes, name) = ledger_xlsx(&report, &Selection { keys })?;
            Ok(Prepared::Save(bytes, name))
        }
        Action::Print { keys } => Ok(Prepared::Print(print_page(&report, &Selection { keys })?)),
    }
}

#[derive(Serialize)]
struct Reply<'a> {
    request_id: u32,
    error: Option<&'a str>,
    saved: bool,
}

fn reply(view: &WebView, request_id: u32, error: Option<&str>, saved: bool) {
    let reply = Reply {
        request_id,
        error,
        saved,
    };
    if let Ok(json) = serde_json::to_string(&reply) {
        let _ = view.evaluate_script(&format!("window.ledgerDesktopResult?.({json});"));
    }
}

fn write_xlsx(path: PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| std::io::Error::other("저장 폴더가 없습니다."))?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.flush()?;
    file.persist(path)?;
    Ok(())
}

fn native_print(view: &WebView) -> Result<()> {
    // ShowPrintUI keeps the print dialog in WebView2 even when the default browser is different.
    let webview = unsafe { view.controller().CoreWebView2()? };
    if let Ok(printer) = webview.cast::<ICoreWebView2_16>() {
        unsafe { printer.ShowPrintUI(COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER)? };
    } else {
        view.print()?;
    }
    Ok(())
}

fn print_window(
    event_loop: &EventLoopWindowTarget<DesktopEvent>,
    parent: &Window,
    context: &mut WebContext,
    bridge: &EventLoopProxy<DesktopEvent>,
    protocol: &Protocol,
    token: String,
) -> Result<PrintWindow> {
    let path = format!("/desktop/print/{token}");
    let url = page_url(&path);
    let window = WindowBuilder::new()
        .with_title("거래처 원장 인쇄")
        .with_inner_size(LogicalSize::new(880.0, 790.0))
        .with_min_inner_size(LogicalSize::new(440.0, 420.0))
        .with_owner_window(parent.hwnd())
        .with_visible(false)
        .build(event_loop)?;
    let loaded_url = url.clone();
    let ipc_url = url.clone();
    let navigation_url = url.clone();
    let loaded = bridge.clone();
    let ipc = bridge.clone();
    let load_token = token.clone();
    let ipc_token = token.clone();
    let protocol = protocol.clone();
    let webview = WebViewBuilder::new_with_web_context(context)
        .with_asynchronous_custom_protocol(SCHEME.into(), move |_, request, responder| {
            protocol.answer(request, responder)
        })
        .with_url(load_url(&path))
        .with_default_context_menus(false)
        .with_browser_accelerator_keys(false)
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_navigation_handler(move |url| url == navigation_url)
        .with_initialization_script(
            "window.addEventListener('DOMContentLoaded', () => {              document.getElementById('print-button')?.addEventListener('click',                () => window.ipc.postMessage('print'));            });",
        )
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Finished) && url == loaded_url {
                let _ = loaded.send_event(DesktopEvent::Print(load_token.clone()));
            }
        })
        .with_ipc_handler(move |event| {
            if event.uri().to_string() == ipc_url && event.body() == "print" {
                let _ = ipc.send_event(DesktopEvent::Print(ipc_token.clone()));
            }
        })
        .build(&window)
        .context("원장 인쇄 창을 열 수 없습니다.")?;
    window.set_visible(true);
    Ok(PrintWindow {
        webview,
        window,
        token,
    })
}

pub fn show_error(message: &str) {
    status(&format!("error: {message}"));
    rfd::MessageDialog::new()
        .set_title(APP_TITLE)
        .set_level(rfd::MessageLevel::Error)
        .set_description(message)
        .show();
}

fn status(message: &str) {
    if let Some(path) = std::env::var_os("LEDGER_DESKTOP_STATUS")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        // One write per line: requests are answered concurrently, and `writeln!` writes the
        // text and the newline separately, so two lines could run together.
        let _ = file.write_all(format!("{message}\n").as_bytes());
    }
}

fn main_webview(
    window: &Window,
    context: &mut WebContext,
    bridge: &EventLoopProxy<DesktopEvent>,
    protocol: &Protocol,
    on_loaded: impl Fn() + 'static,
) -> Result<WebView> {
    let index = page_url("/");
    let ipc_url = index.clone();
    let navigation_url = index.clone();
    let loaded_url = index.clone();
    let ipc = bridge.clone();
    let main_protocol = protocol.clone();
    WebViewBuilder::new_with_web_context(context)
        .with_asynchronous_custom_protocol(SCHEME.into(), move |_, request, responder| {
            main_protocol.answer(request, responder)
        })
        .with_url(load_url("/"))
        .with_default_context_menus(false)
        .with_browser_accelerator_keys(false)
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_navigation_handler(move |url| url == navigation_url)
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Finished) && url == loaded_url {
                on_loaded();
            }
        })
        .with_ipc_handler(move |event| {
            if event.uri().to_string() == ipc_url {
                let message = match event.body().as_str() {
                    "intake" => Some(DesktopEvent::Screen(Screen::Intake)),
                    "results" => Some(DesktopEvent::Screen(Screen::Results)),
                    message => serde_json::from_str(message)
                        .ok()
                        .map(DesktopEvent::Request),
                };
                if let Some(message) = message {
                    let _ = ipc.send_event(message);
                }
            }
        })
        .build(window)
        .context("앱 창을 열 수 없습니다. Microsoft Edge WebView2 Runtime을 확인하세요.")
}

pub fn run() -> Result<()> {
    status("starting desktop application");
    let event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event().build();
    let bridge = event_loop.create_proxy();
    let app = App::default();
    let preview = Preview::default();
    let runtime = tokio::runtime::Runtime::new()?;
    let protocol = Protocol {
        router: router(app.clone()).merge(
            Router::new()
                .route("/desktop/print/{token}", get(preview_page))
                .with_state(preview.clone()),
        ),
        runtime: runtime.handle().clone(),
    };

    let data_dir = match std::env::var_os("LEDGER_WEBVIEW_DATA").map(PathBuf::from) {
        Some(path) => path,
        None => PathBuf::from(
            std::env::var_os("LOCALAPPDATA")
                .context("Windows 로컬 데이터 폴더를 찾을 수 없습니다.")?,
        )
        .join("Ledger Review")
        .join("WebView2"),
    };
    std::fs::create_dir_all(&data_dir)?;
    let mut context = WebContext::new(Some(data_dir));
    let mut builder = WindowBuilder::new()
        .with_title(APP_TITLE)
        .with_inner_size(INTAKE_SIZE)
        .with_min_inner_size(LogicalSize::new(365.0, 315.0))
        .with_visible(false);
    if let Some(area) = cursor_monitor(&event_loop).as_ref().and_then(work_area) {
        builder = builder.with_position(PhysicalPosition::new(area.left + 16, area.top + 16));
    }
    let window = builder.build(&event_loop)?;
    resize_for_screen(&window, Screen::Intake);
    status("created native window");

    let webview = main_webview(&window, &mut context, &bridge, &protocol, || {
        status("loaded interface");
    })?;
    status("created WebView2");
    window.set_visible(true);
    let mut print = None::<PrintWindow>;
    let mut screen = Screen::Intake;

    event_loop.run(move |event, target, control| {
        *control = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if window_id == window.id() {
                    *control = ControlFlow::Exit;
                } else if print.as_ref().is_some_and(|p| p.window.id() == window_id) {
                    print.take();
                    preview.clear();
                }
            }
            Event::UserEvent(DesktopEvent::Request(request)) => {
                let worker = bridge.clone();
                let app = app.clone();
                let request_id = request.request_id;
                std::thread::spawn(move || {
                    let _ = worker
                        .send_event(DesktopEvent::Prepared(request_id, prepare(&app, request)));
                });
            }
            Event::UserEvent(DesktopEvent::Screen(next)) if next != screen => {
                resize_for_screen(&window, next);
                screen = next;
            }
            Event::UserEvent(DesktopEvent::Prepared(id, Err(ApiError(_, message)))) => {
                reply(&webview, id, Some(&message), false);
            }
            Event::UserEvent(DesktopEvent::Prepared(id, Ok(Prepared::Print(html)))) => {
                print.take();
                let token = Uuid::new_v4().simple().to_string();
                preview.put(token.clone(), html);
                match print_window(target, &window, &mut context, &bridge, &protocol, token) {
                    Ok(window) => {
                        print = Some(window);
                        reply(&webview, id, None, false);
                    }
                    Err(error) => {
                        preview.clear();
                        reply(&webview, id, Some(&format!("{error:#}")), false);
                    }
                }
            }
            Event::UserEvent(DesktopEvent::Prepared(id, Ok(Prepared::Save(bytes, name)))) => {
                let path = rfd::FileDialog::new()
                    .set_parent(&window)
                    .set_title("거래처원장 저장")
                    .add_filter("Excel 통합 문서", &["xlsx"])
                    .set_file_name(name)
                    .save_file();
                if let Some(path) = path {
                    let worker = bridge.clone();
                    std::thread::spawn(move || {
                        let _ =
                            worker.send_event(DesktopEvent::Saved(id, write_xlsx(path, &bytes)));
                    });
                } else {
                    reply(&webview, id, None, false);
                }
            }
            Event::UserEvent(DesktopEvent::Saved(id, result)) => match result {
                Ok(()) => reply(&webview, id, None, true),
                Err(err) => reply(
                    &webview,
                    id,
                    Some(&format!("엑셀을 저장할 수 없습니다. {err}")),
                    false,
                ),
            },
            Event::UserEvent(DesktopEvent::Print(token)) => {
                if let Some(window) = print.as_ref().filter(|p| p.token == token)
                    && let Err(err) = native_print(&window.webview)
                {
                    show_error(&format!("인쇄 창을 열 수 없습니다. {err:#}"));
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{LARGE_NAME, check_large_export, large_books};
    use anyhow::ensure;
    use axum::body::Bytes;
    use std::time::{Duration, Instant};
    use tao::platform::{run_return::EventLoopExtRunReturn, windows::EventLoopBuilderExtWindows};

    #[test]
    #[ignore = "requires WebView2 and scripts/large-fixture.py output"]
    fn large_ledger_through_webview() -> Result<()> {
        let app = App::default();
        let runtime = tokio::runtime::Runtime::new()?;
        let preview = Preview::default();
        let mut routes = router(app.clone()).merge(
            Router::new()
                .route("/desktop/print/{token}", get(preview_page))
                .with_state(preview.clone()),
        );
        for (path, bytes) in ["/fixture/ledger.xlsx", "/fixture/opening.xlsx"]
            .into_iter()
            .zip(large_books()?)
        {
            let bytes = Bytes::from(bytes);
            routes = routes.route(
                path,
                get(move || async move { Response::new(Body::from(bytes)) }),
            );
        }
        let protocol = Protocol {
            router: routes,
            runtime: runtime.handle().clone(),
        };
        let folder = tempfile::tempdir()?;
        let exported = folder.path().join("result.xlsx");
        let mut context = WebContext::new(Some(folder.path().join("webview")));
        let mut event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event()
            .with_any_thread(true)
            .build();
        let bridge = event_loop.create_proxy();
        let loaded = bridge.clone();
        let window = WindowBuilder::new()
            .with_inner_size(INTAKE_SIZE)
            .build(&event_loop)?;
        let webview = main_webview(&window, &mut context, &bridge, &protocol, move || {
            let _ = loaded.send_event(DesktopEvent::WindowLoaded);
        })?;
        let deadline = Instant::now() + Duration::from_secs(180);
        let mut stage = "load the app UI";
        let mut result = None;
        let mut print = None::<PrintWindow>;
        event_loop.run_return(|event, target, control| {
            *control = ControlFlow::WaitUntil(deadline);
            let next = (|| -> Result<bool> {
                ensure!(Instant::now() < deadline, "timed out waiting to {stage}");
                match event {
                    Event::UserEvent(DesktopEvent::WindowLoaded) => {
                        stage = "review 526,001 postings in WebView2";
                        webview.evaluate_script(r#"
                            (async () => {
                                const transfer = new DataTransfer();
                                for (const name of ['ledger.xlsx', 'opening.xlsx']) {
                                    const bytes = await (await fetch('/fixture/' + name)).blob();
                                    transfer.items.add(new File([bytes], name));
                                }
                                window.dispatchEvent(new DragEvent('drop', { dataTransfer: transfer, cancelable: true }));
                                document.getElementById('analyze-button').click();
                            })();
                        "#)?;
                    }
                    Event::UserEvent(DesktopEvent::Screen(Screen::Results)) => {
                        stage = "export the review workbook";
                        resize_for_screen(&window, Screen::Results);
                        webview.evaluate_script(r#"document.querySelector('[data-audit="typed"]').click();"#)?;
                    }
                    Event::UserEvent(DesktopEvent::Request(request)) => {
                        let worker = bridge.clone();
                        let app = app.clone();
                        std::thread::spawn(move || {
                            let id = request.request_id;
                            let _ = worker.send_event(DesktopEvent::Prepared(id, prepare(&app, request)));
                        });
                    }
                    Event::UserEvent(DesktopEvent::Prepared(id, Ok(Prepared::Save(bytes, name)))) => {
                        assert_eq!(name, "유형별 거래처원장_2026-11.xlsx");
                        write_xlsx(exported.clone(), &bytes)?;
                        reply(&webview, id, None, true);
                        stage = "open the print preview";
                        webview.evaluate_script("document.getElementById('batch-print').click();")?;
                    }
                    Event::UserEvent(DesktopEvent::Prepared(_, Err(ApiError(_, message)))) => {
                        anyhow::bail!("{stage}: {message}");
                    }
                    Event::UserEvent(DesktopEvent::Prepared(id, Ok(Prepared::Print(html)))) => {
                        assert!(html.contains(LARGE_NAME));
                        let token = Uuid::new_v4().simple().to_string();
                        preview.put(token.clone(), html);
                        print = Some(print_window(target, &window, &mut context, &bridge, &protocol, token)?);
                        reply(&webview, id, None, false);
                    }
                    Event::UserEvent(DesktopEvent::Print(token)) => {
                        if let Some(print) = print.as_ref().filter(|window| window.token == token) {
                            let bridge = bridge.clone();
                            print.webview.evaluate_script_with_callback(
                                "Boolean(document.querySelector('section table')) && document.body.innerText.includes('125,000')",
                                move |value| { let _ = bridge.send_event(DesktopEvent::PrintRendered(value == "true")); },
                            )?;
                        }
                    }
                    Event::UserEvent(DesktopEvent::PrintRendered(rendered)) => {
                        ensure!(rendered, "print preview did not show the expected ledger balance");
                        return Ok(true);
                    }
                    _ => {}
                }
                Ok(false)
            })();
            if !matches!(next, Ok(false)) {
                result = Some(next);
                *control = ControlFlow::Exit;
            }
        });
        ensure!(result.context("Windows event loop exited before the check finished")??);
        check_large_export(std::fs::read(exported)?)?;
        println!(
            "WebView2 reviewed the large ledger, saved the audit workbook, and rendered the print preview."
        );
        Ok(())
    }

    #[test]
    fn window_fits_intake_and_results() -> Result<()> {
        let event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event()
            .with_any_thread(true)
            .build();
        let window = WindowBuilder::new()
            .with_visible(false)
            .with_inner_size(INTAKE_SIZE)
            .build(&event_loop)?;
        let monitor = window.current_monitor().context("missing monitor")?;
        let area = work_area(&monitor).context("missing monitor work area")?;

        resize_for_screen(&window, Screen::Intake);
        let start = window.inner_size();
        let position = window.outer_position()?;
        let margin = (14.0 * window.scale_factor()).round() as i32;
        assert_eq!(position.y, area.top + margin);
        assert_eq!(
            position.x + window.outer_size().width as i32,
            area.right - margin
        );

        resize_for_screen(&window, Screen::Results);
        let results = window.inner_size();
        let position = window.outer_position()?;
        assert!(results.width > start.width && results.height > start.height);
        assert!(position.x >= area.left && position.y >= area.top);
        assert!(position.x + window.outer_size().width as i32 <= area.right);
        assert!(position.y + window.outer_size().height as i32 <= area.bottom);

        resize_for_screen(&window, Screen::Intake);
        assert_eq!(window.inner_size(), start);
        Ok(())
    }
}
