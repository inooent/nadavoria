//! What the apps in a room say to each other, sealed so that the pipe between them cannot read it.
//!
//! Each friend has a key of its own with the host: Noise NN, new for every connection. Whoever has the invite may
//! come in, and the pipe knows the invite's code, so there is nobody to prove oneself to. It keeps what is said from
//! whoever records what goes by.

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};
use snow::{HandshakeState, TransportState};

use super::{Micros, Place};
use crate::{blend::Blend, model::Track};

/// Apps with another number do not understand each other.
pub const VERSION: u8 = 1;
/// Stands before what is sealed; before the first words of two apps stands their version.
const SEALED: u8 = 0;
/// The pipe takes 64 KB, and Noise a little less.
const LONGEST: usize = 65_000;
const TAG: usize = 16;

/// How many songs the room knows ahead, how many a friend adds at once, and how many people there are.
pub const AHEAD: usize = 100;
pub const AT_ONCE: usize = 50;
pub const PEOPLE: usize = 20;
/// Longer than any song, in seconds.
const LONG: RangeInclusive<f64> = 0.0..=200_000.0;
const NAME: usize = 24;
/// Letters of a code.
pub const CODE: usize = 6;

/// A song as the room knows it.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Song {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub secs: u32,
    pub thumb: String,
    /// The friend who added it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by: String,
    /// What is left out of it, and how it comes in after the one before.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cuts: Vec<(f64, f64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub over: Option<Blend>,
}

#[derive(Clone, Copy, Default, PartialEq, Debug, Serialize, Deserialize)]
pub enum How {
    #[default]
    Joining,
    InStep,
    Paused,
}

#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
pub struct Person {
    /// The pipe's number; the host is 0.
    pub n: u16,
    pub name: String,
    pub how: How,
}

/// What a friend asks for. The host's app decides.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum Wish {
    Add(Vec<Song>),
    /// Takes its own songs out again.
    Take(Vec<String>),
    Next,
    Previous,
    Seek(f64),
    Jump(String),
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum Say {
    /// A friend asks the host for its time.
    Ask(Micros),
    Answer {
        asked: Micros,
        got: Micros,
        sent: Micros,
    },
    /// A friend takes part, under this name.
    Hello(String),
    How(How),
    Wish(Wish),
    /// The host's songs from the one that plays on. `list` is another number for each.
    Songs {
        list: u32,
        songs: Vec<Song>,
    },
    /// What the host found out about a song of the list since.
    About(Song),
    /// Everybody, the host first. `free`: friends may skip and seek. `named`: their Discord may name the host, which
    /// an app that does not say so has not allowed.
    People {
        code: String,
        free: bool,
        #[serde(default)]
        named: bool,
        people: Vec<Person>,
    },
    Now {
        list: u32,
        song: usize,
        place: Place,
    },
    /// The host puts this friend out.
    Out,
    /// The host ends the room.
    Over,
}

/// A name as others may see it: nothing is left of one without letters.
pub fn name(typed: &str) -> String {
    let odd = |c: char| {
        c.is_control()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
    };
    let words: Vec<&str> = typed.split(|c: char| c.is_whitespace() || odd(c)).filter(|w| !w.is_empty()).collect();
    words.join(" ").chars().take(NAME).collect::<String>().trim_end().into()
}

/// A code as it may be typed or pasted, also as part of a link; what is missing of it is missing.
pub fn code(typed: &str) -> String {
    let plain = typed.trim().trim_end_matches('/');
    let last = plain.rsplit(['/', '=']).next().unwrap_or(plain);
    let fix = |c: char| match c.to_ascii_uppercase() {
        'O' => Some('0'),
        'I' | 'L' => Some('1'),
        c if c.is_ascii_alphanumeric() => Some(c),
        _ => None,
    };
    last.split(['#', '?']).next().unwrap_or("").chars().filter_map(fix).take(CODE).collect()
}

fn is_id(id: &str) -> bool {
    let plain = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    plain(id, 11) || id.strip_prefix(crate::model::SPOTIFY_TRACK).is_some_and(|s| plain(s, 22))
}

/// Covers come from where the app gets them anyway, so that nobody learns who looks.
fn is_cover(url: &str) -> bool {
    const FROM: [&str; 4] = ["googleusercontent.com", "ytimg.com", "ggpht.com", "scdn.co"];
    let host = url.strip_prefix("https://").and_then(|u| u.split(['/', '?', '#']).next()).unwrap_or("");
    let plain = host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b));
    plain && url.len() <= 500 && FROM.iter().any(|f| host.strip_suffix(f).is_some_and(|h| h.ends_with('.')))
}

fn short(s: &str, most: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(most).collect()
}

impl Song {
    pub fn of(t: &Track) -> Song {
        Song {
            id: t.video_id.clone(),
            title: short(&t.title, 150),
            artist: short(&t.artist, 100),
            secs: t.duration_s,
            thumb: if is_cover(&t.thumb) { t.thumb.clone() } else { String::new() },
            by: t.by.clone(),
            ..Song::default()
        }
    }

    pub fn track(&self) -> Track {
        Track {
            video_id: self.id.clone(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            duration_s: self.secs,
            thumb: self.thumb.clone(),
            by: self.by.clone(),
            ..Track::default()
        }
    }

    /// Makes it safe to use. `false` when it is no song.
    fn tidy(&mut self) -> bool {
        self.title = short(&self.title, 150);
        self.artist = short(&self.artist, 100);
        self.by = name(&self.by);
        self.secs = self.secs.min(100_000);
        if !is_cover(&self.thumb) {
            self.thumb.clear();
        }
        let apart = self.cuts.windows(2).all(|w| w[0].1 <= w[1].0);
        let fine = |c: &(f64, f64)| LONG.contains(&c.0) && LONG.contains(&c.1) && c.0 < c.1;
        if self.cuts.len() > 100 || !apart || !self.cuts.iter().all(fine) {
            self.cuts.clear();
        }
        self.over = self.over.filter(|o| {
            [o.out, o.into].iter().all(|v| LONG.contains(v))
                && (0.1..=30.0).contains(&o.long)
                && (0.0..=o.long).contains(&o.turn)
                && (0.5..=2.0).contains(&o.speed)
                && (0.0..=2.0).contains(&o.level)
                && (0.0..=1.0).contains(&o.echo)
        });
        is_id(&self.id)
    }
}

impl Say {
    /// Nothing of what comes from another app is trusted. `None` when it makes no sense.
    fn tidy(mut self) -> Option<Say> {
        let time = |t: &Micros| t.unsigned_abs() < 1 << 60;
        let fine = match &mut self {
            Say::Ask(t) => time(t),
            Say::Answer { asked, got, sent } => time(asked) && time(got) && time(sent),
            Say::Hello(n) => {
                *n = name(n);
                !n.is_empty()
            }
            Say::How(_) | Say::Out | Say::Over => true,
            Say::Wish(Wish::Add(songs)) => {
                songs.truncate(AT_ONCE);
                songs.retain_mut(|s| s.tidy() && s.id.len() == 11);
                !songs.is_empty()
            }
            Say::Wish(Wish::Take(ids)) => ids.len() <= AT_ONCE && ids.iter().all(|i| is_id(i)),
            Say::Wish(Wish::Seek(s)) => LONG.contains(s),
            Say::Wish(Wish::Jump(id)) => is_id(id),
            Say::Wish(Wish::Next | Wish::Previous) => true,
            // One left out would put the others in the wrong places.
            Say::Songs { songs, .. } => songs.len() <= AHEAD && songs.iter_mut().all(Song::tidy),
            Say::About(s) => s.tidy(),
            Say::People { code: c, people, .. } => {
                *c = code(c);
                people.iter_mut().for_each(|p| p.name = name(&p.name));
                (1..=PEOPLE).contains(&people.len()) && people[0].n == 0
            }
            Say::Now { song, place, .. } => *song < AHEAD && LONG.contains(&place.at) && time(&place.time),
        };
        fine.then_some(self)
    }
}

const NOISE: &str = "Noise_NN_25519_ChaChaPoly_SHA256";

/// The way to one app, once both have agreed on a key.
pub struct Secret(TransportState);

/// A friend's first word.
pub struct Knock(HandshakeState);

fn noise() -> snow::Builder<'static> {
    snow::Builder::new(NOISE.parse().expect("a name that snow knows"))
}

pub enum Greeting {
    In(Secret),
    /// The other app is newer, or older.
    Newer,
    Older,
}

/// Which of the two an app of this version is, or its words.
fn version(bytes: &[u8]) -> Option<Result<&[u8], Greeting>> {
    let (v, rest) = bytes.split_first()?;
    Some(match *v {
        SEALED => return None,
        VERSION => Ok(rest),
        v if v > VERSION => Err(Greeting::Newer),
        _ => Err(Greeting::Older),
    })
}

/// What a friend sends first.
pub fn knock() -> (Knock, Vec<u8>) {
    let mut state = noise().build_initiator().expect("nothing is missing");
    let mut out = vec![VERSION; 1 + 64];
    let n = state.write_message(&[], &mut out[1..]).expect("there is room");
    out.truncate(1 + n);
    (Knock(state), out)
}

/// Whether these are the first words of an app, not something sealed.
pub fn is_knock(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|b| *b != SEALED)
}

/// The host's answer to a friend's first words, and the key they have then. An app of another version gets to know
/// only that.
pub fn let_in(bytes: &[u8]) -> Option<(Vec<u8>, Option<Secret>)> {
    let Ok(words) = version(bytes)? else { return Some((vec![VERSION], None)) };
    let mut state = noise().build_responder().ok()?;
    state.read_message(words, &mut [0; 64]).ok()?;
    let mut out = vec![VERSION; 1 + 96];
    let n = state.write_message(&[], &mut out[1..]).ok()?;
    out.truncate(1 + n);
    Some((out, Some(Secret(state.into_transport_mode().ok()?))))
}

impl Knock {
    /// What the host's answer says.
    pub fn answered(mut self, bytes: &[u8]) -> Option<Greeting> {
        match version(bytes)? {
            Err(other) => Some(other),
            Ok(words) => {
                self.0.read_message(words, &mut [0; 64]).ok()?;
                Some(Greeting::In(Secret(self.0.into_transport_mode().ok()?)))
            }
        }
    }
}

impl Secret {
    pub fn seal(&mut self, what: &Say) -> Vec<u8> {
        let mut plain = serde_json::to_vec(what).expect("it is plain data");
        // Very long titles: the room then knows fewer songs ahead.
        let mut fewer = what.clone();
        while plain.len() > LONGEST - TAG {
            let Say::Songs { songs, .. } = &mut fewer else { break };
            songs.truncate(songs.len() * 3 / 4);
            plain = serde_json::to_vec(&fewer).expect("it is plain data");
        }
        let mut out = vec![SEALED; 1 + plain.len() + TAG];
        let n = self.0.write_message(&plain, &mut out[1..]).unwrap_or(0);
        out.truncate(1 + n);
        out
    }

    pub fn open(&mut self, bytes: &[u8]) -> Option<Say> {
        let sealed = bytes.strip_prefix(&[SEALED])?;
        let mut plain = vec![0; sealed.len()];
        let n = self.0.read_message(sealed, &mut plain).ok()?;
        serde_json::from_slice::<Say>(&plain[..n]).ok()?.tidy()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two() -> (Secret, Secret) {
        let (knock, words) = knock();
        let (answer, host) = let_in(&words).unwrap();
        let Some(Greeting::In(friend)) = knock.answered(&answer) else { panic!("not let in") };
        (host.unwrap(), friend)
    }

    fn song(id: &str) -> Song {
        Song { id: id.into(), title: "Diri".into(), ..Song::default() }
    }

    #[test]
    fn what_is_sealed_only_the_other_opens() {
        let (mut host, mut friend) = two();
        let bytes = friend.seal(&Say::Hello(" Sinta ".into()));
        assert!(!bytes.windows(5).any(|w| w == b"Sinta"));
        assert_eq!(two().0.open(&bytes), None);
        assert_eq!(host.open(&bytes), Some(Say::Hello("Sinta".into())));
        assert_eq!(host.open(&bytes), None, "not twice");
        assert_eq!(friend.open(&host.seal(&Say::Ask(7))), Some(Say::Ask(7)));
    }

    #[test]
    fn apps_of_other_versions_get_to_know() {
        let (knock, mut words) = knock();
        words[0] = VERSION + 1;
        let (answer, secret) = let_in(&words).unwrap();
        assert!(secret.is_none());
        assert_eq!(answer, [VERSION]);
        assert!(matches!(knock.answered(&[VERSION + 1]), Some(Greeting::Newer)));
        assert!(let_in(&[VERSION, 1, 2]).is_none() && let_in(&[]).is_none());
    }

    #[test]
    fn a_hundred_long_titles_fit() {
        let (mut host, mut friend) = two();
        let long = Song {
            title: "音".repeat(150),
            artist: "楽".repeat(100),
            thumb: format!("https://lh3.googleusercontent.com/{}", "x".repeat(300)),
            ..song("dQw4w9WgXcQ")
        };
        let bytes = host.seal(&Say::Songs { list: 1, songs: vec![long; AHEAD] });
        assert!(bytes.len() <= 65_535, "{}", bytes.len());
        let Some(Say::Songs { songs, .. }) = friend.open(&bytes) else { panic!("it did not arrive") };
        assert!(songs.len() > 30, "{}", songs.len());
    }

    #[test]
    fn nothing_odd_comes_through() {
        let (mut host, mut friend) = two();
        let mut hear = |s: Say| friend.open(&host.seal(&s));
        let place = |at| Place { at, time: 0, playing: true };
        for odd in [
            Say::Now { list: 0, song: 0, place: place(1e300) },
            Say::Now { list: 0, song: 0, place: place(-1.0) },
            Say::Now { list: 0, song: AHEAD, place: place(1.0) },
            Say::Ask(Micros::MIN),
            Say::Hello("\u{202E}\n ".into()),
            Say::Songs { list: 0, songs: vec![song("../../etc")] },
            Say::Wish(Wish::Add(vec![song("spotify:track:0000000000000000000000")])),
            Say::Wish(Wish::Seek(-5.0)),
            Say::People { code: String::new(), free: true, named: true, people: vec![] },
        ] {
            assert_eq!(hear(odd.clone()), None, "{odd:?}");
        }
        let sly = Song {
            thumb: "https://evil.example/ytimg.com".into(),
            title: "a\u{7}b".into(),
            cuts: vec![(5.0, 1e12)],
            over: Some(Blend { out: 1.0, into: 0.0, long: 1e9, turn: 0.0, speed: 1.0, level: 0.0, echo: 0.0 }),
            ..song("dQw4w9WgXcQ")
        };
        let Some(Say::About(s)) = hear(Say::About(sly)) else { panic!("the song itself is fine") };
        assert_eq!((s.thumb.as_str(), s.title.as_str(), s.cuts.len(), s.over), ("", "ab", 0, None));
    }

    #[test]
    fn a_host_that_says_nothing_of_its_name_keeps_it() {
        let old = r#"{"People":{"code":"K7P2MX","free":true,"people":[{"n":0,"name":"Rafi","how":"InStep"}]}}"#;
        assert!(matches!(serde_json::from_str(old), Ok(Say::People { named: false, free: true, .. })));
    }

    #[test]
    fn covers_come_from_where_they_come_from_anyway() {
        for (url, fine) in [
            ("https://lh3.googleusercontent.com/x=w60", true),
            ("https://i.ytimg.com/vi/x/hq.jpg", true),
            ("http://i.ytimg.com/vi/x/hq.jpg", false),
            ("https://evilytimg.com/x", false),
            ("https://me@i.ytimg.com/x", false),
            ("https://evil.example?.ytimg.com", false),
        ] {
            assert_eq!(is_cover(url), fine, "{url}");
        }
    }

    #[test]
    fn codes_and_names_as_people_type_them() {
        for typed in
            ["k7p 2mx", "K7P-2MX", "nadavoria://join/K7P2MX", " https://rooms.fireis.my.id/K7P-2MX#x ", "K7P2MX/"]
        {
            assert_eq!(code(typed), "K7P2MX", "{typed}");
        }
        assert_eq!((code("oil"), code("")), ("011".into(), String::new()));
        assert_eq!(name("  Ra\u{200B}fi\n the   Great "), "Ra fi the Great");
        assert_eq!(name(&"é".repeat(40)).chars().count(), 24);
    }
}
