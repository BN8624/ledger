use super::{ApiError, App, Selection, audit_xlsx, find_report, ledger_xlsx, print_page, router};
use anyhow::{Context, Result};
use axum::{
    Router,
    extract::{Path, State},
    http::{StatusCode, header},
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
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    platform::windows::{WindowBuilderExtWindows, WindowExtWindows},
    window::{Window, WindowBuilder},
};
use uuid::Uuid;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER, ICoreWebView2_16,
};
use windows::core::Interface;
use wry::{
    NewWindowResponse, PageLoadEvent, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
};

const APP_TITLE: &str = "거래처 원장 대조";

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
    url: String,
    token: String,
) -> Result<PrintWindow> {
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
    let webview = WebViewBuilder::new_with_web_context(context)
        .with_url(url)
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
        let _ = writeln!(file, "{message}");
    }
}

pub fn run() -> Result<()> {
    status("starting desktop application");
    let event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event().build();
    let bridge = event_loop.create_proxy();
    let app = App::default();
    let preview = Preview::default();
    let runtime = tokio::runtime::Runtime::new()?;
    let listener = runtime.block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))?;
    let address = listener.local_addr()?;
    let root = format!("http://{address}");
    let index = format!("{root}/");
    status(&format!("interface address: {index}"));
    let server = router(app.clone()).merge(
        Router::new()
            .route("/desktop/print/{token}", get(preview_page))
            .with_state(preview.clone()),
    );
    let server_task = runtime.spawn(async move {
        let _ = axum::serve(listener, server).await;
    });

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
    let window = WindowBuilder::new()
        .with_title(APP_TITLE)
        .with_inner_size(LogicalSize::new(1240.0, 840.0))
        .with_min_inner_size(LogicalSize::new(440.0, 550.0))
        .build(&event_loop)?;
    status("created native window");

    let ipc_url = index.clone();
    let navigation_url = index.clone();
    let loaded_url = index.clone();
    let ipc = bridge.clone();
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url(index)
        .with_default_context_menus(false)
        .with_browser_accelerator_keys(false)
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_navigation_handler(move |url| url == navigation_url)
        .with_initialization_script("window.ledgerDesktop = true;")
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Finished) && url == loaded_url {
                status("loaded interface");
            }
        })
        .with_ipc_handler(move |event| {
            if event.uri().to_string() == ipc_url
                && let Ok(request) = serde_json::from_str(event.body())
            {
                let _ = ipc.send_event(DesktopEvent::Request(request));
            }
        })
        .build(&window)
        .context("앱 창을 열 수 없습니다. Microsoft Edge WebView2 Runtime을 확인하세요.")?;
    status("created WebView2");
    window.set_visible(true);
    let mut print = None::<PrintWindow>;

    event_loop.run(move |event, target, control| {
        *control = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if window_id == window.id() {
                    server_task.abort();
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
            Event::UserEvent(DesktopEvent::Prepared(id, Err(ApiError(_, message)))) => {
                reply(&webview, id, Some(&message), false);
            }
            Event::UserEvent(DesktopEvent::Prepared(id, Ok(Prepared::Print(html)))) => {
                print.take();
                let token = Uuid::new_v4().simple().to_string();
                preview.put(token.clone(), html);
                let url = format!("{root}/desktop/print/{token}");
                match print_window(target, &window, &mut context, &bridge, url, token) {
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
