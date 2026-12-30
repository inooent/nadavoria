//! A window with a web page in it, in a process of its own: the player never loads a browser. It ends
//! with whoever started it.

use std::{
    cell::RefCell,
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, GetCookiesCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK, CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2,
        ICoreWebView2_2, ICoreWebView2_13, ICoreWebView2Controller, ICoreWebView2EnvironmentOptions,
    },
    NavigationCompletedEventHandler, SourceChangedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::{COLORREF, E_POINTER, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
            Gdi::CreateSolidBrush,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, PCWSTR, PWSTR, w},
};

use crate::{error::Result, log, net::host};

/// Of a window that somebody signs in with.
const SIZE: (i32, i32) = (520, 720);

/// This program as another process, which ends once the input it is given does.
pub fn child(flag: &str) -> Result<Child> {
    let mut c = Command::new(std::env::current_exe()?);
    Ok(c.arg(flag).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?)
}

/// Deletes what a browser stored. It lets go of its files a moment after its window closed.
pub fn forget(folder: &Path) -> bool {
    for _ in 0..50 {
        if !folder.exists() || std::fs::remove_dir_all(folder).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    log::line("what the browser stored is still there");
    false
}

thread_local!(static VIEW: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) });

/// Shows the page `start` until the window is closed. `arrived` is told of each page that is there.
pub fn sign_in(
    start: &str,
    folder: &Path,
    proxy: Option<&str>,
    shown: bool,
    arrived: impl Fn(&ICoreWebView2, HWND) -> windows::core::Result<()> + 'static,
) -> windows::core::Result<()> {
    std::thread::spawn(|| {
        let _ = std::io::stdin().read_to_end(&mut vec![]);
        std::process::exit(0);
    });
    let (window, page) = open("Sign in to Nadavoria", SIZE, shown, folder, proxy)?;
    unsafe {
        let mut token = 0;
        let moved = SourceChangedEventHandler::create(Box::new(move |page, _| {
            // Whose page it is, where a browser would show it.
            let title = format!("{} – Sign in to Nadavoria", host(&address(page.as_ref())));
            SetWindowTextW(window, &HSTRING::from(title))
        }));
        page.add_SourceChanged(&moved, &mut token)?;
        let done = NavigationCompletedEventHandler::create(Box::new(move |page, _| match page {
            Some(page) => arrived(&page, window),
            None => Ok(()),
        }));
        page.add_NavigationCompleted(&done, &mut token)?;
        page.Navigate(&HSTRING::from(start))?;
    }
    run(|_| ());
    Ok(())
}

/// Opens a window with an empty page.
pub fn open(
    title: &str,
    size: (i32, i32),
    shown: bool,
    folder: &Path,
    proxy: Option<&str>,
) -> windows::core::Result<(HWND, ICoreWebView2)> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let window = open_window(title, size, shown)?;
        let view = open_view(window, folder, proxy)?;
        let page = view.CoreWebView2()?;
        if let Ok(p) = page.cast::<ICoreWebView2_13>().and_then(|p| p.Profile()) {
            let _ = p.SetPreferredColorScheme(COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK);
        }
        let s = page.Settings()?;
        s.SetAreDevToolsEnabled(false)?;
        s.SetIsStatusBarEnabled(false)?;
        VIEW.set(Some(view));
        fit(window);
        Ok((window, page))
    }
}

/// Lives until the window is gone, or somebody posts that it is time to quit. `see` gets each message first.
pub fn run(mut see: impl FnMut(&MSG)) {
    let mut m = MSG::default();
    unsafe {
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            see(&m);
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        if let Some(view) = VIEW.take() {
            let _ = view.Close();
        }
    }
}

pub fn address(page: Option<&ICoreWebView2>) -> String {
    let mut url = PWSTR::null();
    match page {
        Some(page) if unsafe { page.Source(&mut url) }.is_ok() => take_pwstr(url),
        _ => String::new(),
    }
}

/// The names and values of the cookies that go to `url`.
pub fn cookies(
    page: &ICoreWebView2,
    url: &str,
    then: impl FnOnce(Vec<(String, String)>) + 'static,
) -> windows::core::Result<()> {
    let got = GetCookiesCompletedHandler::create(Box::new(move |_, list| {
        let mut all = vec![];
        if let Some(list) = list {
            unsafe {
                let mut n = 0;
                list.Count(&mut n)?;
                for i in 0..n {
                    let c = list.GetValueAtIndex(i)?;
                    let (mut name, mut value) = (PWSTR::null(), PWSTR::null());
                    c.Name(&mut name)?;
                    c.Value(&mut value)?;
                    all.push((take_pwstr(name), take_pwstr(value)));
                }
            }
        }
        then(all);
        Ok(())
    }));
    unsafe { page.cast::<ICoreWebView2_2>()?.CookieManager()?.GetCookies(&HSTRING::from(url), &got) }
}

/// One that shows lies in the middle of the window it was asked for in.
unsafe fn open_window(title: &str, size: (i32, i32), shown: bool) -> windows::core::Result<HWND> {
    unsafe {
        let module = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: module,
            hIcon: LoadIconW(Some(module), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: CreateSolidBrush(COLORREF(0x001c0d17)),
            lpszClassName: w!("NadavoriaPage"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let mut under = RECT::default();
        let _ = GetWindowRect(GetForegroundWindow(), &mut under);
        let dpi = GetDpiForSystem() as i32;
        let (w, h) = (size.0 * dpi / 96, size.1 * dpi / 96);
        let (x, y) = ((under.left + under.right - w) / 2, (under.top + under.bottom - h) / 2);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            &HSTRING::from(title),
            if shown { WS_OVERLAPPEDWINDOW | WS_VISIBLE } else { WS_OVERLAPPEDWINDOW },
            x.max(0),
            y.max(0),
            w,
            h,
            None,
            None,
            Some(module),
            None,
        )?;
        if !shown {
            return Ok(window);
        }
        let dark = 1i32;
        let _ = DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), 4);
        let _ = SetForegroundWindow(window);
        Ok(window)
    }
}

fn open_view(window: HWND, folder: &Path, proxy: Option<&str>) -> windows::core::Result<ICoreWebView2Controller> {
    let failed = |_| windows::core::Error::from(E_POINTER);
    let folder = HSTRING::from(folder);
    let options = CoreWebView2EnvironmentOptions::default();
    // Drawing on the graphics card costs some 200 MB. The same for all windows: one browser of a folder
    // that is still closing refuses the next with other options.
    let proxy = proxy.map(|p| format!(" --proxy-server=\"{p}\"")).unwrap_or_default();
    unsafe { options.set_additional_browser_arguments(format!("--disable-gpu{proxy}")) };
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let (tx, rx) = mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |h| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, &options, &h)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |r, made| r.map(|()| drop(tx.send(made)))),
    )
    .map_err(failed)?;
    let environment = rx.recv().ok().flatten().ok_or(E_POINTER)?;
    let (tx, rx) = mpsc::channel();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |h| unsafe {
            environment.CreateCoreWebView2Controller(window, &h).map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |r, made| r.map(|()| drop(tx.send(made)))),
    )
    .map_err(failed)?;
    Ok(rx.recv().ok().flatten().ok_or(E_POINTER)?)
}

fn fit(window: HWND) {
    VIEW.with_borrow(|v| {
        if let Some(v) = v {
            let mut r = RECT::default();
            unsafe {
                let _ = GetClientRect(window, &mut r);
                let _ = v.SetBounds(r);
                let _ = v.SetIsVisible(true);
            }
        }
    });
}

unsafe extern "system" fn on_message(window: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_SIZE => fit(window),
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        _ => return unsafe { DefWindowProcW(window, m, w, l) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_browser_stored_is_deleted() {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("sign-in/EBWebView")).unwrap();
        std::fs::write(data.path().join("sign-in/EBWebView/Cookies"), "x").unwrap();
        std::fs::write(data.path().join("session.json"), "{}").unwrap();
        assert!(forget(&data.path().join("sign-in")) && forget(&data.path().join("never")));
        assert!(!data.path().join("sign-in").exists() && data.path().join("session.json").exists());
    }
}
