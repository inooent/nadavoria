//! Signing in on Google's own page, in a window of its own (`browser`). The cookies come back through a
//! pipe. The browser profile stays until sign-out.

use std::{
    io::{Read, Write},
    path::Path,
    process::ChildStdin,
    sync::Mutex,
};

use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

use crate::{
    account::{can_sign, parse_cookies},
    browser,
    catalog::MUSIC,
    error::{Error, Result},
    net::usable_proxy,
    os,
    store::{Paths, Settings, read_json},
};

/// Google's sign-in for YouTube, which goes on to YouTube Music.
const START: &str = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F";
pub(crate) const FOLDER: &str = "sign-in";

/// What the renewal that runs hangs on.
static RENEWAL: Mutex<Option<ChildStdin>> = Mutex::new(None);

/// Ends the hidden browser, if one runs.
pub fn stop_renewal() {
    RENEWAL.lock().unwrap().take();
}

/// Opens the window and waits for it. The cookies of the account, or `Cancelled` when the user closed it.
pub fn ask(data: &Path, refresh: bool) -> Result<String> {
    if refresh && !data.join(FOLDER).is_dir() {
        return Err(Error::SessionRejected);
    }
    let shut = || Error::Refused("The sign-in window did not open. You can still sign in with a cookie.".into());
    let mut child = browser::child(if refresh { "--refresh-youtube" } else { "--sign-in" })?;
    // It closes itself once this end is gone.
    let mut leash = child.stdin.take();
    if refresh {
        *RENEWAL.lock().unwrap() = leash.take();
    }
    let mut sealed = Vec::new();
    child.stdout.take().ok_or_else(shut)?.read_to_end(&mut sealed)?;
    let ended = child.wait()?;
    if !ended.success() {
        return Err(shut());
    }
    if sealed.is_empty() {
        return Err(Error::Cancelled);
    }
    String::from_utf8(os::unseal(&sealed)?).map_err(|_| shut())
}

/// Whether the page that is open is YouTube Music itself, which ends the way through the sign-in.
fn arrived(url: &str) -> bool {
    url.strip_prefix(MUSIC).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The other process: shows the page, writes the cookies to the pipe, and ends.
pub fn window(refresh: bool) -> windows::core::Result<()> {
    if refresh {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(20));
            std::process::exit(1);
        });
    }
    let paths = Paths::from_env();
    let folder = paths.data.join(FOLDER);
    // Who signs in again may want another account than the one the browser still knows.
    if !refresh {
        browser::forget(&folder);
    }
    let settings: Settings = read_json(&paths.settings());
    browser::sign_in(START, &folder, usable_proxy(&settings.proxy).0, !refresh, move |page, window| {
        if !arrived(&browser::address(Some(page))) {
            return Ok(());
        }
        browser::cookies(page, MUSIC, move |all| {
            let line = all.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; ");
            if can_sign(&parse_cookies(&line)) {
                if let Ok(sealed) = os::seal(line.as_bytes()) {
                    let _ = std::io::stdout().write_all(&sealed);
                }
            } else if !refresh {
                return;
            }
            let _ = unsafe { DestroyWindow(window) };
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_youtube_music_itself_gives_cookies() {
        for (url, yes) in [
            ("https://music.youtube.com", true),
            ("https://music.youtube.com/?cbrd=1", true),
            ("https://music.youtube.com.evil.test/", false),
            ("https://accounts.google.com/?continue=https://music.youtube.com/", false),
            ("http://music.youtube.com/", false),
            ("", false),
        ] {
            assert_eq!(arrived(url), yes, "{url}");
        }
    }
}
