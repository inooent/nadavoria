#![windows_subsystem = "windows"]

use std::{sync::Arc, time::Duration};

use nadavoria::{
    app,
    cache::Cache,
    catalog::{Catalog, SignedOut},
    engine::{Cmd, Engine, Event, Sound, cpal_output},
    error::{Error, Result},
    formats::Quality,
    innertube::InnerTube,
    log, lyrics,
    model::{Filter, Item, Track},
    net::{Http, Origins},
    os, pack,
    resolver::Resolver,
    romaji::{self, Reader},
    selftest, signin,
    store::Paths,
    ui::{self, scene, shell},
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AttachConsole(process: u32) -> i32;
}

/// A windows-subsystem program has no console of its own; borrow the terminal's.
fn attach_console() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Plays one video id to the end, printing where it is.
fn play(id: &str, volume: f32) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let run = || -> Result<()> {
        let yt = Arc::new(InnerTube::new(Http::new(None)?, Origins::default()));
        let resolver = Arc::new(Resolver::new(yt, Quality::Best));
        let cache = Cache::open(&Paths::from_env().cache, 2 << 30)?;
        let track = cache.track(&Track { video_id: id.into(), ..Track::default() }, &resolver)?;
        let engine = Engine::spawn(cpal_output(), Box::new(move |e| drop(tx.send(e))));
        engine.send(Cmd::Volume(volume));
        engine.send(Cmd::Load { generation: 1, track: Sound::File(track), at: Duration::ZERO, play: true });
        for e in rx {
            println!("{e:?}");
            match e {
                Event::Ended { .. } => break,
                Event::Failed { why, .. } => return Err(Error::Unplayable(why)),
                _ => {}
            }
        }
        Ok(())
    };
    run().inspect_err(|e| println!("{e}")).is_ok()
}

/// Finds a song and prints its lyrics, with where they are from.
fn lyrics(song: &str) -> bool {
    let run = || -> Result<bool> {
        let yt = Arc::new(InnerTube::new(Http::new(None)?, Origins::default()));
        let found = Catalog::new(yt.clone(), Arc::new(SignedOut)).search(song, Filter::Songs)?;
        let Some(t) = found.iter().find_map(|i| if let Item::Track(t) = i { Some(t) } else { None }) else {
            return Ok(false);
        };
        println!("{} - {} ({} s, {})", t.artist, t.title, t.duration_s, t.video_id);
        let Some(l) = lyrics::fetch(&yt, t)? else { return Ok(false) };
        println!("{}, timed: {}, by: {}", l.source, l.synced, l.by.map_or("-".into(), |c| c.name));
        let japanese = romaji::is_japanese(l.lines.iter().map(|l| &*l.text));
        let reader = japanese.then(|| Reader::open(&yt.http, &Paths::from_env().dictionary())).transpose()?;
        for l in l.lines {
            println!("{:>8} {}", l.at_ms, l.text);
            if let Some(read) = reader.as_ref().map(|r| r.read(&l.text)).filter(|r| !r.is_empty()) {
                println!("{:9}{read}", "");
            }
        }
        Ok(true)
    };
    run().unwrap_or_else(|e| {
        println!("{e}");
        false
    })
}

/// Says of each theme's file whether something is wrong with it.
fn check_themes(files: &[String]) -> bool {
    let check = |file: &String| {
        let (name, faults) = match std::fs::read(file).map_err(Error::from).and_then(|b| pack::read(&b)) {
            Ok(p) => (p.name.clone(), scene::faults(&p)),
            Err(e) => (file.clone(), vec![e.to_string()]),
        };
        if faults.is_empty() {
            println!("{name}: fine");
        }
        faults.iter().for_each(|f| println!("{name}: {f}"));
        faults.is_empty()
    };
    if files.is_empty() {
        println!("--check-theme needs one or more .theme files.");
    }
    !files.is_empty() && files.iter().filter(|f| !check(f)).count() == 0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--selftest") {
        attach_console();
        std::process::exit(if selftest::run(&args[1..]) { 0 } else { 1 });
    }
    if args.first().map(String::as_str) == Some("--play") {
        let volume = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(1.0);
        attach_console();
        std::process::exit(if args.get(1).is_some_and(|id| play(id, volume)) { 0 } else { 1 });
    }
    if args.first().map(String::as_str) == Some("--lyrics") {
        attach_console();
        std::process::exit(if lyrics(&args[1..].join(" ")) { 0 } else { 1 });
    }
    if args.first().map(String::as_str) == Some("--check-theme") {
        attach_console();
        std::process::exit(if check_themes(&args[1..]) { 0 } else { 1 });
    }
    if let Some(flag @ ("--sign-in" | "--refresh-youtube")) = args.first().map(String::as_str) {
        std::process::exit(if signin::window(flag == "--refresh-youtube").is_ok() { 0 } else { 1 });
    }
    if args.first().map(String::as_str) == Some("--spotify-sign-in") {
        std::process::exit(if os::spotify_window().is_ok() { 0 } else { 1 });
    }
    if let [flag, process] = &args[..]
        && flag == "--after"
        && let Ok(process) = process.parse()
    {
        shell::wait_for(process);
    }
    let link = args.first().filter(|a| a.starts_with("nadavoria:"));
    if let Err(e) = window(link.map(String::as_str)) {
        log::line(&format!("ended: {e}"));
        std::process::exit(1);
    }
}

fn window(link: Option<&str>) -> Result<()> {
    let paths = Paths::from_env();
    // The one that runs, or will in a moment, takes it from there.
    if let Some(link) = link {
        os::heard::leave_invite(&paths.data, link);
    }
    // A copy with a folder of its own runs beside the usual one.
    if std::env::var_os("NADA_DATA").is_none() {
        if !shell::first_instance(ui::show_window) {
            return Ok(());
        }
        os::take_links();
    }
    app::start(paths)
}
