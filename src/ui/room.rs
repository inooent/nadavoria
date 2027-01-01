//! "Listen with friends" as the window shows it: what `room::live` tells goes to `Together`, and what somebody does
//! there comes back.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use slint::{Global, ModelRc, Timer, TimerMode, VecModel};

use super::{Ui, later};
use crate::{
    Listener, Together,
    model::Track,
    os,
    player::Snapshot,
    room::{
        live::{INVITE, Phase, View},
        say::{self, How, Wish},
    },
};

/// How long the window says something in passing, and how long what was added can be taken back.
const PASSING: Duration = Duration::from_secs(3);
const UNDO: Duration = Duration::from_secs(7);

/// What `Ui` holds of it.
#[derive(Default)]
pub(super) struct Shown {
    view: RefCell<View>,
    /// The word in passing that shows, until the timer is over.
    said: RefCell<String>,
    passing: Timer,
    /// A guest there now, and before.
    guest: Cell<bool>,
}

/// The letter for one box of the code; none is typed yet for the last ones.
fn letter(code: &str, i: i32) -> &str {
    usize::try_from(i).ok().and_then(|i| code.get(i..i + 1)).unwrap_or("")
}

impl Ui {
    pub(super) fn connect_room(self: &Rc<Self>) {
        let t = Together::get(&self.window);
        t.set_name(self.app.settings.lock().unwrap().room_name.as_str().into());
        macro_rules! on {
            ($set:ident, |$ui:ident $(, $arg:ident)*| $body:expr) => {
                let me = Rc::downgrade(self);
                t.$set(move |$($arg),*| {
                    if let Some($ui) = me.upgrade() {
                        $body;
                    }
                });
            };
        }
        on!(on_start, |ui| ui.with_name(|ui, name| ui.app.room.open(name)));
        on!(on_join, |ui| ui.with_name(|ui, name| ui.app.room.join(name)));
        on!(on_look, |ui, typed| {
            // A name that was typed before the code counts.
            ui.with_name(|_, _| ());
            ui.look_into(&say::code(&typed))
        });
        t.on_letters(|typed| say::code(&typed).into());
        t.on_letter(|code, i| letter(&code, i).into());
        on!(on_leave, |ui| ui.app.room.leave());
        on!(on_shut, |ui| {
            // Whoever only looked is gone again.
            if matches!(ui.app.room.view().phase, Phase::Looking | Phase::Found) {
                ui.app.room.leave();
            }
            ui.app.room.dismiss();
            ui.show_player();
        });
        on!(on_set_free, |ui, on| ui.app.room.set_free(on));
        on!(on_set_named, |ui, on| {
            ui.change(|s| s.room_named = on);
            ui.app.room.set_named(on);
        });
        on!(on_remove, |ui, n| ui.app.room.remove(n as u16));
        on!(on_share, |ui| os::share(&format!("Listen with me on Nadavoria: {}", invite(&ui.app.room.view().code))));
        on!(on_undo, |ui| ui.app.room.undo());
        os::heard::on_invite(|| later(|ui| ui.invited()));
        // The link that started the app waits for the first page.
        later(|ui| ui.invited());
    }

    /// Goes on with the name that was typed, or the one from before.
    fn with_name(&self, f: impl FnOnce(&Ui, &str)) {
        let t = Together::get(&self.window);
        let typed = say::name(&t.get_typed());
        if !typed.is_empty() {
            t.set_name(typed.as_str().into());
            t.set_typed("".into());
            self.change(|s| s.room_name = typed);
        }
        let name = t.get_name();
        if !name.is_empty() {
            f(self, &name);
        }
    }

    fn look_into(self: &Rc<Self>, code: &str) {
        let room = &self.app.room;
        let now = room.view();
        if code.len() == say::CODE {
            if now.phase != Phase::Looking || now.code != code {
                room.look(code);
            }
        } else if now.phase == Phase::Looking {
            room.leave();
        } else if !now.trouble.is_empty() {
            room.dismiss();
            self.show_player();
        }
    }

    /// Somebody opened an invite. It changes nothing before they say so.
    fn invited(self: &Rc<Self>) {
        let Some(code) = os::heard::invite() else { return };
        let now = self.app.room.view();
        if now.phase == Phase::In && now.code != code {
            return self.app.player.hint("Leave this room first, then open the invite again.");
        }
        if now.phase != Phase::In {
            self.look_into(&code);
        }
        // What it shows is already on its way, so that the panel opens with it.
        self.show_player();
        Together::get(&self.window).set_open(true);
    }

    pub(super) fn show_room(self: &Rc<Self>, s: &Snapshot) {
        let v = self.app.room.view();
        self.pass(s, &v);
        let t = Together::get(&self.window);
        let guest = s.guest.is_some();
        t.set_guest(guest);
        t.set_bound(s.guest.as_ref().is_some_and(|g| !g.1));
        t.set_can_undo(s.brief && !v.undo.is_empty());
        if self.together.guest.replace(guest) != guest {
            // Whose songs the queue shows, and what can be done with them.
            self.show_rows(true);
        }
        if *self.together.view.borrow() == v {
            return;
        }
        t.set_phase(match v.phase {
            Phase::Off => 0,
            Phase::Opening => 1,
            Phase::Looking => 2,
            Phase::Found => 3,
            Phase::In => 4,
        });
        t.set_leads(v.leads);
        t.set_free(v.free);
        t.set_named(v.named);
        t.set_host(v.people.first().map(|p| p.name.as_str()).unwrap_or_default().into());
        t.set_code(written(&v.code).into());
        t.set_invite(invite(&v.code).into());
        t.set_count(v.people.len() as i32);
        t.set_with(with(&v).into());
        let song = v.song.clone().unwrap_or_default();
        t.set_title(song.title.into());
        t.set_artist(song.artist.into());
        t.set_thumb(song.thumb.into());
        t.set_trouble(v.trouble.as_str().into());
        t.set_old(v.old);
        t.set_lost(v.lost);
        if self.together.view.borrow().people != v.people || self.together.view.borrow().me != v.me {
            t.set_people(ModelRc::new(VecModel::from(listeners(&v))));
        }
        *self.together.view.borrow_mut() = v;
    }

    /// Takes a word in passing away again.
    fn pass(self: &Rc<Self>, s: &Snapshot, v: &View) {
        let now = if s.brief { s.message.as_str() } else { "" };
        if *self.together.said.borrow() == now {
            return;
        }
        *self.together.said.borrow_mut() = now.into();
        if now.is_empty() {
            return self.together.passing.stop();
        }
        let (room, player) = (self.app.room.clone(), self.app.player.clone());
        let after = if v.undo.is_empty() { PASSING } else { UNDO };
        self.together.passing.start(TimerMode::SingleShot, after, move || {
            room.keep_added();
            player.dismiss();
        });
    }

    /// Whether what the queue holds is somebody else's.
    pub(super) fn is_guest(&self) -> bool {
        self.app.player.snapshot().guest.is_some()
    }

    /// Under which name songs of this one's are in the room's queue.
    fn room_name(&self) -> Option<String> {
        let v = self.together.view.borrow();
        v.people.iter().find(|p| p.n == v.me && v.phase == Phase::In).map(|p| p.name.clone())
    }

    /// Whether this friend added it.
    pub(super) fn is_mine(&self, t: &Track) -> bool {
        !t.by.is_empty() && self.room_name().is_some_and(|n| n == t.by)
    }

    /// A friend takes its own song out again.
    pub(super) fn take_back(&self, t: &Track) -> bool {
        self.is_guest() && self.is_mine(t) && self.app.player.wish(Wish::Take(vec![t.video_id.clone()]))
    }
}

/// A code as people write it.
fn written(code: &str) -> String {
    if code.len() == say::CODE && code.is_ascii() { format!("{}-{}", &code[..3], &code[3..]) } else { code.into() }
}

fn invite(code: &str) -> String {
    format!("{INVITE}{}", written(code))
}

/// Who else is there, in few words.
fn with(v: &View) -> String {
    if v.phase != Phase::In {
        return String::new();
    }
    let others: Vec<&str> = v.people.iter().filter(|p| p.n != v.me).map(|p| &*p.name).collect();
    match others[..] {
        [] if v.leads => format!("Room {} is open", written(&v.code)),
        [] => String::new(),
        [one] => format!("With {one}"),
        [one, two] => format!("With {one} and {two}"),
        [one, ..] => format!("With {one} and {} others", others.len() - 1),
    }
}

fn listeners(v: &View) -> Vec<Listener> {
    let how = |p: &say::Person| match p.how {
        _ if p.n == 0 && p.how == How::Paused => "Host, paused",
        _ if p.n == 0 => "Host",
        How::Joining => "Joining…",
        How::InStep => "In step",
        How::Paused => "Paused",
    };
    let one = |p: &say::Person| Listener {
        n: p.n as i32,
        name: p.name.as_str().into(),
        initial: p.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
        how: how(p).into(),
        me: p.n == v.me,
        joined: p.how != How::Joining,
    };
    v.people.iter().map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::say::Person;

    fn room(me: u16, names: &[&str]) -> View {
        let person = |(n, name): (usize, &&str)| Person { n: n as u16, name: name.to_string(), how: How::InStep };
        let people = names.iter().enumerate().map(person).collect();
        View { phase: Phase::In, leads: me == 0, me, people, code: "K7P2MX".into(), ..View::default() }
    }

    #[test]
    fn the_player_tells_who_listens() {
        assert_eq!(with(&View::default()), "");
        assert_eq!(with(&room(0, &["Rafi"])), "Room K7P-2MX is open");
        assert_eq!(with(&room(1, &["Rafi", "Sinta"])), "With Rafi");
        assert_eq!(with(&room(0, &["Rafi", "Sinta", "Dewi"])), "With Sinta and Dewi");
        assert_eq!(with(&room(2, &["Rafi", "Sinta", "Dewi", "Budi"])), "With Rafi and 2 others");
    }

    #[test]
    fn each_letter_of_a_code_has_its_box() {
        let boxes =
            |typed: &str| (0..7).map(|i| letter(&say::code(typed), i).to_string()).collect::<Vec<_>>().join("|");
        assert_eq!(boxes("k7p-2"), "K|7|P|2|||");
        assert_eq!(boxes(&invite("K7P2MX")), "K|7|P|2|M|X|");
        assert_eq!((letter("K7", -1), letter("", 0)), ("", ""));
    }

    #[test]
    fn an_invite_leads_back_to_its_room() {
        assert_eq!(invite("K7P2MX"), "https://rooms.nadavoria.cv/K7P-2MX");
        assert_eq!(say::code(&invite("K7P2MX")), "K7P2MX");
        assert_eq!(say::code(&format!("Listen with me on Nadavoria: {}", invite("K7P2MX"))), "K7P2MX");
        assert_eq!(say::code("nadavoria://join/K7P2MX"), "K7P2MX");
    }

    #[test]
    fn everybody_has_a_word_beside_the_name() {
        let mut v = room(1, &["rafi", "Ünal"]);
        v.people[0].how = How::Paused;
        v.people[1].how = How::Joining;
        let said: Vec<_> = listeners(&v).into_iter().map(|l| (l.initial, l.how, l.me, l.joined)).collect();
        assert_eq!(
            said,
            [("R".into(), "Host, paused".into(), false, true), ("Ü".into(), "Joining…".into(), true, false)]
        );
    }
}
